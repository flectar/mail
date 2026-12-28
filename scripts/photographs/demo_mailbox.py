"""The README's demo mailbox as real mail: a small mail server on this machine
holds it, and the released app fetches it as it does everybody's. Both use a
made-up password.

What the mailbox holds comes from resources/screenshots, as in the drawn
screenshots. Its week is the one the open message reports on.
"""
import datetime, json, mailbox, re, sqlite3, time
from email import message_from_bytes
from email.message import EmailMessage
from email.policy import SMTP, default
from email.utils import format_datetime
from pathlib import Path
from demo_server import Message, Server

# The mail's own day. The app shows times of today and dates of other days.
TODAY = datetime.datetime(2026, 9, 8, 9, 41)
PORT = 14143
PASSWORD = "demo"
ACCOUNTS = {"Flectar": "alex@flectar.com", "Flectar Support": "support@flectar.com"}
# How many messages the file of older mail has.
OLD_MAIL = 340
LABELS = {"Reports": "#4a86e8", "Marketing": "#e0708a"}
# One of all accounts, for the list of labels.
SHARED_LABEL = ("Follow up", "#8b5cf6")
# The sender's icons come with remote images, which the app leaves off at first.
# The app reads no settings without undoSendSeconds.
SETTINGS = {"theme": "system", "undoSendSeconds": 10, "loadRemoteImages": True}
FOLDERS = {"Sent": r"\Sent", "Archive": r"\Archive", "Junk": r"\Junk", "Trash": r"\Trash", "Drafts": r"\Drafts"}

def pdf(title):
    """A page with a title, small and whole."""
    return page(f"BT /F1 20 Tf 72 720 Td ({title}) Tj ET".encode())


def page(text, size=b"612 792"):
    parts = [b"<</Type/Catalog/Pages 2 0 R>>", b"<</Type/Pages/Kids[3 0 R]/Count 1>>",
             b"<</Type/Page/Parent 2 0 R/MediaBox[0 0 %s]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>" % size,
             b"<</Length %d>>stream\n%s\nendstream" % (len(text), text), b"<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>"]
    out, places = b"%PDF-1.4\n", []
    for number, part in enumerate(parts, 1):
        places.append(len(out))
        out += b"%d 0 obj%s endobj\n" % (number, part)
    table = len(out)
    out += b"xref\n0 6\n0000000000 65535 f \n" + b"".join(b"%010d 00000 n \n" % p for p in places)
    return out + b"trailer<</Size 6/Root 1 0 R>>\nstartxref\n%d\n%%%%EOF\n" % table


def launch_plan(svg):
    """The page the drawn pictures show, which is an SVG of filled outlines, as a
    PDF. Nothing else is in it, so this knows no other SVG."""
    out = ["0.595 0 0 -0.595 0 842 cm"]

    def color(value):
        return " ".join(f"{int(value[at:at + 2], 16) / 255:.3f}" for at in (1, 3, 5))

    def outline(path):
        x = y = 0.0
        for word, numbers in re.findall(r"([MLHVQZ])([^MLHVQZ]*)", path):
            numbers = [float(one) for one in re.findall(r"-?[\d.]+", numbers)]
            step = {"M": 2, "L": 2, "H": 1, "V": 1, "Q": 4, "Z": 1}[word]
            for at in range(0, len(numbers) or 1, step):
                some = numbers[at:at + step]
                if word == "Z":
                    out.append("h")
                elif word == "Q":
                    # PDF has cubic curves only.
                    (a, b, end, low) = some
                    curve = x + 2 / 3 * (a - x), y + 2 / 3 * (b - y), end + 2 / 3 * (a - end), low + 2 / 3 * (b - low), end, low
                    out.append(" ".join(f"{one:.2f}" for one in curve) + " c")
                    x, y = end, low
                else:
                    x = some[0] if word in "MLH" else x
                    y = some[-1] if word in "MLV" else y
                    out.append(f"{x:.2f} {y:.2f} {'m' if word == 'M' and not at else 'l'}")
    group = "none"
    for tag, given in re.findall(r"<(/?\w+)([^>]*)>", svg):
        given = dict(re.findall(r'([\w-]+)="([^"]*)"', given))
        if tag == "g":
            group = given["fill"]
        if tag not in ("path", "rect"):
            continue
        fill, stroke = given.get("fill", "none" if "stroke" in given else group), given.get("stroke", "none")
        if tag == "rect":
            out.append(" ".join(given.get(one, "0") for one in ("x", "y", "width", "height")) + " re")
        if fill != "none":
            out.insert(-1 if tag == "rect" else len(out), f"{color(fill)} rg")
        if stroke != "none":
            out.insert(-1 if tag == "rect" else len(out), f"{color(stroke)} RG {given.get('stroke-width', '1')} w")
        if tag == "path":
            outline(given["d"])
        out.append("f" if fill != "none" else "S")
    return page("\n".join(out).encode(), b"595 842")


def when(words):
    """The time a line of the demo mailbox shows: "9:41 AM", "Sep 7"."""
    try:
        clock = datetime.datetime.strptime(words, "%I:%M %p")
        return TODAY.replace(hour=clock.hour, minute=clock.minute)
    except ValueError:
        day = datetime.datetime.strptime(f"{words} {TODAY.year}", "%b %d %Y")
        return day.replace(hour=11, minute=20)


class Mailbox:
    def __init__(self, pictures, log=None):
        self.pictures, self.log = Path(pictures), log
        self.server, self.count, self.added = None, 0, set()
        self.folders = {address: {"INBOX": [], **{name: [] for name in FOLDERS}} for address in ACCOUNTS.values()}
        self.folders[ACCOUNTS["Flectar Support"]]["Customers"] = []

    def put(self, address, folder, message, date, *flags):
        """Lay one message into a folder, dated as it arrived."""
        date = date.astimezone()
        message["Date"] = format_datetime(date)
        self.count += 1
        message["Message-ID"] = f"<demo-{self.count}@{message['From'].addresses[0].domain}>"
        self.folders[address][folder].append((date, message.as_bytes(policy=SMTP), flags))

    def fill(self):
        data = json.loads((self.pictures / "demo-data.json").read_text())
        for line in data["emails"]:
            address = ACCOUNTS[line["account"]]
            message = EmailMessage()
            message["From"] = f'{line["sender"]} <{line["address"]}>'
            message["To"] = address
            message["Subject"] = line["subject"]
            words = line["preview"].rstrip("…").rstrip(".") + "."
            # A code stands on a line of its own, as in the real message.
            words = words.replace("482913. ", "482913\n\n")
            if line.get("selected"):
                message.set_content(data["selected_plain_text"])
                message.add_alternative((self.pictures / "demo-email.html").read_text(), subtype="html")
            else:
                message.set_content(words + "\n")
            file = line.get("attachment")
            if file:
                name = file["stem"] + file["extension"]
                kind = ("application", "pdf") if file["kind"] == "pdf" else ("application", "zip")
                body = pdf(file["stem"]) if kind[1] == "pdf" else b"PK\x05\x06" + bytes(18)
                for number in range(line.get("attachment_total", 1)):
                    message.add_attachment(body, maintype=kind[0], subtype=kind[1],
                                           filename=name if not number else f"{file['stem']} ({number + 1}){file['extension']}")
            flags = [flag for flag, on in {"\\Seen": not line.get("unread"), "\\Flagged": line.get("starred")}.items() if on]
            self.put(address, "INBOX", message, when(line["time"]), *flags, *(label["name"] for label in line.get("labels", [])))
        self.fill_folders()

    def fill_folders(self):
        """What stands behind the counts beside the other folders."""
        alex, support = ACCOUNTS.values()
        for address, folder, sender, to, subject, day, flags in [
            (alex, "Sent", alex, "no-reply@cloudflare.com", "Re: Your weekly traffic report", "Sep 7", "\\Seen"),
            (support, "Sent", support, "customer@example.com", "Re: Help with my import", "Sep 6", "\\Seen"),
            (alex, "Drafts", alex, "team@example.com", "Notes for the launch", "Sep 5", "\\Seen \\Draft"),
            (alex, "Drafts", alex, "maya@example.com", "Design review", "Sep 3", "\\Seen \\Draft"),
            (support, "Drafts", support, "customer@example.com", "Your question", "Sep 4", "\\Seen \\Draft"),
            (alex, "Junk", "offers@example.net", alex, "You have been selected", "Sep 2", ""),
            (support, "Junk", "winner@example.net", support, "Claim your reward", "Sep 1", ""),
            (alex, "Archive", "team@example.com", alex, "Notes from the last meeting", "Aug 20", "\\Seen"),
            *[(support, "Customers", f"customer{n}@example.com", support, subject, f"Sep {n}", "")
              for n, subject in enumerate(["Help with my import", "A question about folders", "Dark mode", "Thank you"], 1)],
        ]:
            message = EmailMessage()
            message["From"], message["To"], message["Subject"] = sender, to, subject
            message.set_content("Hello,\n\nplease see below.\n")
            self.put(address, folder, message, when(day), *flags.split())

    def answer(self):
        """The open message becomes the newest of a conversation: last week's
        report and what Alex wrote to it arrive too."""
        report = next(raw for _, raw, _ in self.folders[ACCOUNTS["Flectar"]]["INBOX"] if b"Subject: Your weekly traffic report" in raw)
        newest = message_from_bytes(report, policy=default)
        for folder, sender, to, subject, day, words in [
            ("INBOX", newest["From"], newest["To"], newest["Subject"], "Sep 1", "Last week's traffic report is ready to review."),
            ("Sent", f"Alex Morgan <{ACCOUNTS['Flectar']}>", newest["From"], f"Re: {newest['Subject']}", "Sep 7",
             "Thanks, the new caching rules seem to be working well."),
        ]:
            message = EmailMessage()
            message["From"], message["To"], message["Subject"] = sender, to, subject
            message["References"] = newest["Message-ID"]
            message.set_content(words + "\n")
            self.arrive(folder, message, day)

    def arrive(self, folder, message, day):
        """Lay a message into a folder of the first account while the server runs."""
        self.put(ACCOUNTS["Flectar"], folder, message, when(day), "\\Seen")
        date, raw, flags = self.folders[ACCOUNTS["Flectar"]][folder][-1]
        box = self.server.accounts[ACCOUNTS["Flectar"]][folder]
        box.append(Message(len(box) + 1, raw, date, flags))

    def letters(self):
        """What Maya Chen wrote in the last weeks, and Alex's answers."""
        maya, alex = "Maya Chen <maya@cloudflare.com>", f"Alex Morgan <{ACCOUNTS['Flectar']}>"
        for folder, subject, day, words, file in [
            ("Archive", "Partnership overview", "Aug 12", "Here is the overview we talked about.", "Partnership overview.pdf"),
            ("Sent", "Re: Partnership overview", "Aug 13", "Thank you. I read it with the team today.", ""),
            ("Archive", "Joint announcement", "Aug 24", "Would the second week of October suit you?", ""),
            ("Sent", "Re: Joint announcement", "Aug 25", "It would. I keep the 8th free.", ""),
            ("Archive", "Draft of the announcement", "Sep 3", "A first draft is attached.", "Announcement.pdf"),
            ("Sent", "Re: Draft of the announcement", "Sep 4", "Two small remarks, otherwise it is ready.", ""),
        ]:
            message = EmailMessage()
            message["From"], message["To"] = (alex, maya) if folder == "Sent" else (maya, alex)
            message["Subject"] = subject
            message.set_content(words + "\n")
            if file:
                message.add_attachment(self.paper(), maintype="application", subtype="pdf", filename=file)
            self.arrive(folder, message, day)

    def paper(self):
        """A document of one page, as large as others are."""
        return launch_plan((self.pictures / "demo-pdf-preview.svg").read_text())

    @property
    def old_mail(self):
        """The mail of last year in one file, as other programs save it."""
        path = Path.home() / "Mail of 2025.mbox"
        if not path.exists():
            saved = mailbox.mbox(path)
            for number in range(OLD_MAIL):
                message = EmailMessage()
                date = datetime.datetime(2025, 1, 2, 9) + datetime.timedelta(days=number)
                message["From"], message["To"] = "Team <team@example.com>", ACCOUNTS["Flectar"]
                message["Subject"], message["Date"] = f"Notes of {date:%B} {date.day}", format_datetime(date.astimezone())
                message["Message-ID"] = f"<notes-{number}@example.com>"
                message.set_content("What we talked about today, and who takes care of it.\n" * 40)
                if not number % 90:
                    message.add_attachment(self.paper(), maintype="application", subtype="pdf", filename="Plan.pdf")
                saved.add(mailbox.mboxMessage(message))
            saved.close()
        return path

    def imported(self, store):
        """Whether all of it is in the app."""
        return ask(store, "SELECT count(*) FROM messages JOIN accounts ON accounts.id = account_id WHERE mail_protocol = 'local'")[0][0] == OLD_MAIL

    def start(self):
        self.fill()
        accounts = {
            address: {name: [Message(uid, raw, date, flags) for uid, (date, raw, flags) in enumerate(sorted(mails, key=lambda m: m[0]), 1)]
                      for name, mails in folders.items()}
            for address, folders in self.folders.items()}
        self.server = Server(PORT, accounts, FOLDERS, PASSWORD, self.log)
        self.server.start()

    def stop(self):
        if self.server:
            self.server.shutdown()


def add_accounts(store):
    """Both accounts and their labels, in a store the app has made."""
    settings = {
        "mailHistory": "all", "download": "messages",
        "security": {"signingFingerprint": "", "signByDefault": False, "requireEncryption": False, "recipientKeys": {}},
        "connection": {"incomingSecurity": "none", "smtpSecurity": "none", "trustedCertificatePem": "",
                       "certificateExceptions": [], "proxy": {"use": "app"}, "incomingLogin": "automatic", "smtpLogin": "automatic"},
    }
    con = sqlite3.connect(store)
    con.execute("PRAGMA foreign_keys = ON")
    now = int(time.time() * 1000)
    for number, (name, address) in enumerate(ACCOUNTS.items(), 1):
        con.execute(
            "INSERT INTO accounts (id, email, name, display_name, provider, auth_kind, mail_protocol, username, incoming_host,"
            " incoming_port, smtp_host, smtp_port, created_at, settings_json, sort_order)"
            " VALUES (?, ?, ?, 'Alex Morgan', 'generic', 'password', 'imap', ?, '127.0.0.1', ?, '127.0.0.1', ?, ?, ?, ?)",
            (number, address, name, address, PORT, PORT + 1, now, json.dumps(settings), number - 1))
    for place, (name, color) in enumerate(LABELS.items()):
        con.execute("INSERT INTO labels (name, color, keyword, position, scope, owner_account_id, origin)"
                    " VALUES (?, ?, ?, ?, 'account', 1, 'user')", (name, color, name, place))
    con.execute("INSERT INTO labels (name, color, keyword, position, scope, origin) VALUES (?, ?, 'follow=20up', 2, 'global', 'user')",
                SHARED_LABEL)
    con.commit()
    con.close()


def snooze(store):
    """One conversation comes back in October, so that the sidebar lists Snoozed."""
    con = sqlite3.connect(store)
    con.execute("INSERT INTO snoozes (thread_id, account_id, wake_at, orig_folder_id)"
                " SELECT thread_id, account_id, ?, folder_id FROM messages WHERE subject = 'Notes from the last meeting'",
                (int(datetime.datetime(2027, 10, 1, 9).timestamp() * 1000),))
    con.commit()
    con.close()


def ask(store, sql, *values):
    con = sqlite3.connect(f"file:{store}?mode=ro", uri=True, timeout=5)
    try:
        return con.execute(sql, values).fetchall()
    finally:
        con.close()


def fetched(store, count):
    """Whether the app holds every message, with nothing wrong at an account."""
    return ask(store, "SELECT count(*) FROM messages WHERE body_state = 'cached'")[0][0] >= count


def tabs(store, *more):
    """The three tabs, as the app keeps them, and those of more conversations."""
    def thread(subject):
        return ask(store, "SELECT thread_id FROM messages WHERE subject = ?", subject)[0][0]
    def mail(subject):
        return {"location": {"workspace": "mail", "scope": "Unified Inbox", "conversation": thread(subject)}, "title": subject}
    return {"active": 0, "tabs": [
        mail("Your weekly traffic report"), mail("Dependabot resolved 3 alerts"), *map(mail, more),
        {"location": {"workspace": "calendar", "date": f"{TODAY:%Y-%m-%d}", "mode": "month"}, "title": "Calendar"}]}
