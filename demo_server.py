"""A small mail server (IMAP4rev1, RFC 3501) for the demo mailbox: it holds a few
messages in memory and gives them to the app, on this machine alone."""
import re, socketserver, threading
from email import message_from_bytes
from email.policy import default
from email.utils import getaddresses

CAN = "IMAP4rev1 SPECIAL-USE IDLE"


def quoted(text):
    """A string or NIL, as RFC 3501 writes them."""
    if text is None:
        return b"NIL"
    raw = str(text).encode()
    if any(byte > 126 or byte in b'"\\\r\n' for byte in raw):
        return b"{%d}\r\n%s" % (len(raw), raw)
    return b'"' + raw + b'"'


def grouped(parts):
    return b"(" + b" ".join(parts) + b")"


def parameters(pairs):
    return grouped([quoted(v) for pair in pairs.items() for v in pair]) if pairs else b"NIL"


def raw_parts(raw):
    """A message or part as its header block, with the empty line, and its body."""
    head, _, body = raw.partition(b"\r\n\r\n")
    return head + b"\r\n\r\n", body


SPLIT = {}  # the parts of a large mail, so that it is taken apart once and not for each of its parts


def children(raw):
    """The parts of a multipart, as they stand in it."""
    if len(raw) < 100_000:
        return split(raw)
    if id(raw) not in SPLIT:
        SPLIT[id(raw)] = raw, split(raw)
    return SPLIT[id(raw)][1]


def split(raw):
    head, body = raw_parts(raw)
    mark = message_from_bytes(head, policy=default).get_boundary()
    if mark is None:
        return []
    pieces = re.split(rb"(?:^|\r\n)--" + re.escape(mark.encode()) + rb"(?:--)?[ \t]*(?:\r\n|$)", body)
    return pieces[1:-1]


def structure(raw):
    head, body = raw_parts(raw)
    part = message_from_bytes(head, policy=default)
    kind, sub = part.get_content_type().split("/")
    place = part.get_content_disposition()
    shown = grouped([quoted(place), parameters({"filename": part.get_filename()} if part.get_filename() else {})]) if place else b"NIL"
    given = dict(part["Content-Type"].params) if part["Content-Type"] else {}
    if kind == "multipart":
        return b"(" + b"".join(structure(one) for one in children(raw)) + b" " + b" ".join(
            [quoted(sub), parameters(given), shown, b"NIL"]) + b")"
    fields = [quoted(kind), quoted(sub), parameters(given), quoted(part["Content-ID"]), b"NIL",
              quoted(part.get("Content-Transfer-Encoding", "7bit")), b"%d" % len(body)]
    if kind == "text":
        fields.append(b"%d" % body.count(b"\r\n"))
    return grouped(fields + [b"NIL", shown, b"NIL"])


def envelope(raw):
    mail = message_from_bytes(raw_parts(raw)[0], policy=default)

    def people(name):
        found = getaddresses([str(v) for v in mail.get_all(name, [])])
        rows = [grouped([quoted(n or None), b"NIL", *map(quoted, address.split("@", 1))]) for n, address in found]
        return b"(" + b"".join(rows) + b")" if rows else b"NIL"
    sender = people("From")
    return grouped([quoted(mail["Date"]), quoted(mail["Subject"]), sender, sender, sender, people("To"), people("Cc"),
                    people("Bcc"), quoted(mail["In-Reply-To"]), quoted(mail["Message-ID"])])


def section(raw, name):
    """What BODY[name] asks for."""
    while found := re.match(r"(\d+)(?:\.|$)", name):
        parts = children(raw)
        number, rest = int(found[1]), name[found.end():]
        if not parts and number == 1:
            part = raw
        elif number <= len(parts):
            part = parts[number - 1]
        else:
            return None
        if not rest:
            return raw_parts(part)[1]
        if rest == "MIME":
            return raw_parts(part)[0]
        raw, name = part, rest
    head, body = raw_parts(raw)
    if name == "":
        return raw
    if name == "HEADER":
        return head
    if name == "TEXT":
        return body
    if found := re.match(r"HEADER\.FIELDS(\.NOT)? \((.*)\)", name):
        wanted = {field.strip('"').lower() for field in found[2].split()}
        fields = re.findall(rb"[^\r\n]+\r\n(?:[ \t][^\r\n]*\r\n)*", head)
        return b"".join(f for f in fields if (f.split(b":")[0].decode().lower() in wanted) != bool(found[1])) + b"\r\n"
    return None


class Message:
    def __init__(self, uid, raw, date, flags):
        self.uid, self.raw, self.date, self.flags = uid, raw, date, set(flags)


class Session(socketserver.StreamRequestHandler):
    def say(self, *parts):
        self.wfile.write(b"".join(p.encode() if isinstance(p, str) else p for p in parts) + b"\r\n")

    def handle(self):
        self.account = self.folder = None
        self.say(f"* OK [CAPABILITY {CAN}] ready")
        try:
            while line := self.command():
                tag, _, rest = line.partition(" ")
                verb, _, rest = rest.partition(" ")
                by_uid = verb.upper() == "UID"
                if by_uid:
                    verb, _, rest = rest.partition(" ")
                do = getattr(self, "do_" + verb.lower(), None)
                answer = do(rest, by_uid) if do else "BAD not here"
                self.server.heard(line if verb.upper() != "LOGIN" else "LOGIN", answer or "OK")
                self.say(f"{tag} {answer or 'OK done'}")
                if verb.upper() == "LOGOUT":
                    return
        except (ConnectionError, ValueError):
            return

    def command(self):
        """One line, with its literals put in as quoted strings."""
        line = ""
        while True:
            part = self.rfile.readline().decode()
            if not part:
                return ""
            line += part.rstrip("\r\n")
            found = re.search(r"\{(\d+)\+?\}$", line)
            if not found:
                return line
            self.say("+ go on")
            text = self.rfile.read(int(found[1])).decode()
            line = line[:found.start()] + '"' + text + '"'

    def words(self, rest):
        return [a or b for a, b in re.findall(r'"([^"]*)"|(\([^)]*\)|[^\s"]+)', rest)]

    def do_capability(self, rest, by_uid):
        self.say(f"* CAPABILITY {CAN}")

    def do_noop(self, rest, by_uid):
        pass

    do_check = do_noop

    def do_login(self, rest, by_uid):
        name, word = self.words(rest)[:2]
        if name not in self.server.accounts or word != self.server.password:
            return "NO [AUTHENTICATIONFAILED] wrong name or password"
        self.account = self.server.accounts[name]
        return f"OK [CAPABILITY {CAN}] welcome"

    def do_logout(self, rest, by_uid):
        self.say("* BYE")

    def do_list(self, rest, by_uid):
        if self.words(rest)[-1] == "" or rest.endswith('""'):
            return self.say('* LIST (\\Noselect) "/" ""')
        for name in self.account:
            use = self.server.uses.get(name)
            self.say(f'* LIST (\\HasNoChildren{" " + use if use else ""}) "/" "{name}"')

    def do_lsub(self, rest, by_uid):
        for name in self.account:
            self.say(f'* LSUB () "/" "{name}"')

    def do_status(self, rest, by_uid):
        name = self.words(rest)[0]
        if name not in self.account:
            return "NO no such mailbox"
        box = self.account[name]
        known = {"MESSAGES": len(box), "RECENT": 0, "UIDNEXT": len(box) + 1, "UIDVALIDITY": 1,
                 "UNSEEN": sum("\\Seen" not in one.flags for one in box)}
        items = re.search(r"\(([^)]*)\)\s*$", rest)[1].upper().split()
        self.say(f'* STATUS "{name}" ({" ".join(f"{i} {known[i]}" for i in items if i in known)})')

    def do_select(self, rest, by_uid, mode="READ-WRITE"):
        name = self.words(rest)[0]
        name = "INBOX" if name.upper() == "INBOX" else name
        if name not in self.account:
            return "NO no such mailbox"
        self.folder = box = self.account[name]
        flags = " ".join(sorted({"\\Answered", "\\Flagged", "\\Deleted", "\\Seen", "\\Draft"} | {f for one in box for f in one.flags}))
        self.say(f"* FLAGS ({flags})")
        self.say(f"* OK [PERMANENTFLAGS ({flags} \\*)] kept")
        self.say(f"* {len(box)} EXISTS")
        self.say("* 0 RECENT")
        self.say("* OK [UIDVALIDITY 1] same")
        self.say(f"* OK [UIDNEXT {len(box) + 1}] next")
        return f"OK [{mode}] open"

    def do_examine(self, rest, by_uid):
        return self.do_select(rest, by_uid, "READ-ONLY")

    def do_close(self, rest, by_uid):
        self.folder = None

    do_unselect = do_close

    def do_idle(self, rest, by_uid):
        self.say("+ idling")
        self.rfile.readline()

    def chosen(self, numbers):
        """The messages of a set. Their numbers and UIDs are the same here."""
        last = len(self.folder)
        found = set()
        for part in numbers.split(","):
            ends = [last if end == "*" else int(end) for end in part.split(":")]
            found.update(range(min(ends), max(ends) + 1))
        return [one for one in self.folder if one.uid in found]

    def do_search(self, rest, by_uid):
        words, found = rest.upper().split(), self.folder
        for number, word in enumerate(words):
            if word == "UID" or re.fullmatch(r"[\d:*,]+", word):
                numbers = words[number + 1] if word == "UID" else word
                found = [one for one in found if one in self.chosen(numbers)]
            elif word.removeprefix("UN") in ("SEEN", "FLAGGED", "DELETED", "ANSWERED"):
                flag = "\\" + word.removeprefix("UN").capitalize()
                found = [one for one in found if (flag in one.flags) != word.startswith("UN")]
            elif word != "ALL" and word not in ("UTF-8", "CHARSET") and not words[number - 1] == "UID":
                self.server.heard(f"SEARCH {rest}", "a word that isn't known")
        self.say("* SEARCH", "".join(f" {one.uid}" for one in found))

    def do_fetch(self, rest, by_uid):
        numbers, _, items = rest.partition(" ")
        items = re.findall(r"BODY(?:\.PEEK)?\[[^\]]*\](?:<\d+\.\d+>)?|[A-Z0-9.]+", items.strip().upper())
        for one in self.chosen(numbers):
            parts = [b"UID %d" % one.uid] if by_uid or "UID" in items else []
            for item in items:
                if item == "FLAGS":
                    parts.append(b"FLAGS (" + " ".join(sorted(one.flags)).encode() + b")")
                elif item == "INTERNALDATE":
                    parts.append(b'INTERNALDATE "' + one.date.strftime("%d-%b-%Y %H:%M:%S %z").encode() + b'"')
                elif item == "RFC822.SIZE":
                    parts.append(b"RFC822.SIZE %d" % len(one.raw))
                elif item == "ENVELOPE":
                    parts.append(b"ENVELOPE " + envelope(one.raw))
                elif item in ("BODYSTRUCTURE", "BODY"):
                    parts.append(item.encode() + b" " + structure(one.raw))
                elif found := re.match(r"BODY(\.PEEK)?\[([^\]]*)\](?:<(\d+)\.(\d+)>)?", item):
                    text, origin = section(one.raw, found[2]), ""
                    if text is not None and found[3]:
                        text, origin = text[int(found[3]):][:int(found[4])], f"<{found[3]}>"
                    name = f"BODY[{found[2]}]{origin} ".encode()
                    parts.append(name + (b"NIL" if text is None else b"{%d}\r\n%s" % (len(text), text)))
                elif item != "UID":
                    self.server.heard(f"FETCH {item}", "not known")
            self.say(b"* %d FETCH " % one.uid, grouped(parts))

    def do_store(self, rest, by_uid):
        numbers, how, flags = rest.split(" ", 2)
        flags = set(flags.strip("()").split())
        for one in self.chosen(numbers):
            one.flags = one.flags | flags if how[0] == "+" else one.flags - flags if how[0] == "-" else flags
            if "SILENT" not in how.upper():
                self.say(f"* {one.uid} FETCH (UID {one.uid} FLAGS ({' '.join(sorted(one.flags))}))")


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = daemon_threads = True

    def __init__(self, port, accounts, uses, password, log=None):
        super().__init__(("127.0.0.1", port), Session)
        self.accounts, self.uses, self.password, self.log = accounts, uses, password, log

    def heard(self, line, answer):
        if self.log:
            with open(self.log, "a") as notes:
                notes.write(f"{answer[:40]} <- {line[:300]}\n")

    def start(self):
        threading.Thread(target=self.serve_forever, daemon=True).start()
