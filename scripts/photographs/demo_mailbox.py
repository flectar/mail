"""The README's demo mailbox as real mail: a small mail server on this machine
holds it, and the released app fetches it as it does everybody's. Both use a
made-up password.

What the mailbox holds comes from resources/screenshots, as in the drawn
screenshots. Its week is the one the open message reports on.
"""
import datetime, json, sqlite3, time
from email.message import EmailMessage
from email.policy import SMTP
from email.utils import format_datetime
from pathlib import Path
from demo_server import Message, Server

# The mail's own day. The app shows times of today and dates of other days.
TODAY = datetime.datetime(2026, 9, 8, 9, 41)
PORT = 14143
PASSWORD = "demo"
ACCOUNTS = {"Flectar": "alex@flectar.com", "Flectar Support": "support@flectar.com"}
LABELS = {"Reports": "#4a86e8", "Marketing": "#e0708a"}
# One of all accounts, for the list of labels.
SHARED_LABEL = ("Follow up", "#8b5cf6")
# The sender's icons come with remote images, which the app leaves off at first.
# The app reads no settings without undoSendSeconds.
SETTINGS = {"theme": "system", "undoSendSeconds": 10, "loadRemoteImages": True}
FOLDERS = {"Sent": r"\Sent", "Archive": r"\Archive", "Junk": r"\Junk", "Trash": r"\Trash", "Drafts": r"\Drafts"}

def pdf(title):
    """A page with a title, small and whole."""
    text = f"BT /F1 20 Tf 72 720 Td ({title}) Tj ET".encode()
    parts = [b"<</Type/Catalog/Pages 2 0 R>>", b"<</Type/Pages/Kids[3 0 R]/Count 1>>",
             b"<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>",
             b"<</Length %d>>stream\n%s\nendstream" % (len(text), text), b"<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>"]
    out, places = b"%PDF-1.4\n", []
    for number, part in enumerate(parts, 1):
        places.append(len(out))
        out += b"%d 0 obj%s endobj\n" % (number, part)
    table = len(out)
    out += b"xref\n0 6\n0000000000 65535 f \n" + b"".join(b"%010d 00000 n \n" % p for p in places)
    return out + b"trailer<</Size 6/Root 1 0 R>>\nstartxref\n%d\n%%%%EOF\n" % table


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
        self.server, self.count = None, 0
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


def tabs(store):
    """The three tabs, as the app keeps them."""
    def thread(subject):
        return ask(store, "SELECT thread_id FROM messages WHERE subject = ?", subject)[0][0]
    def mail(subject):
        return {"location": {"workspace": "mail", "scope": "Unified Inbox", "conversation": thread(subject)}, "title": subject}
    return {"active": 0, "tabs": [
        mail("Your weekly traffic report"), mail("Dependabot resolved 3 alerts"),
        {"location": {"workspace": "calendar", "date": f"{TODAY:%Y-%m-%d}", "mode": "month"}, "title": "Calendar"}]}
