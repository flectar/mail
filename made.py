"""made.py : the made-up mailbox of docs/performance.md on this machine, and an account for it in the app's store. Shared by win-start.py and mac-start.py."""
import datetime, email.utils, importlib.util, json, os, random, re, sqlite3, sys, time, hashlib, struct, zlib
from pathlib import Path
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import demo_server as ds
PORT, NAME, WORD = 14143, "testuser", "made-up"
OUT = DATA = None
class Live(ds.Session):
    def do_idle(self, rest, by_uid):
        self.say("+ idling"); self.server.idle.append(self)
        try: self.rfile.readline()
        finally: self.server.idle.remove(self)

def mailbox():
    spec = importlib.util.spec_from_file_location("made", Path(__file__).with_name("generate-benchmark-mailbox.py")); m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
    random.seed(20261103); make = m.Generator(20261103, time.time()); boxes = {"Drafts": [], "Trash": [], "Junk": []}; at = 0
    for name, count in (("INBOX", 600), ("Archive", 200), ("Sent", 60)):
        mails = sorted((make.message(i) for i in range(at, at + count)), key=lambda x: x[0]); at += count
        boxes[name] = [ds.Message(uid, raw.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n"), datetime.datetime.fromtimestamp(sent).astimezone(), [f for f, c in (("\\Seen", "S"), ("\\Flagged", "F")) if c in flags])
                       for uid, (sent, raw, flags) in enumerate(mails, 1)]
    s = ds.Server(PORT, {NAME: boxes}, {"Sent": r"\Sent", "Archive": r"\Archive", "Junk": r"\Junk", "Trash": r"\Trash", "Drafts": r"\Drafts"}, WORD, str(OUT / "server.log"))
    s.RequestHandlerClass = Live; s.idle = []; s.start()
    def deliver():
        nonlocal at
        while True:
            sent, raw, _ = make.message(at); at += 1
            if b"multipart/alternative" in raw[:1500]: break
        box = boxes["INBOX"]; raw = re.sub(rb"(?m)^Date: .*$", b"Date: " + email.utils.formatdate(localtime=True).encode(), raw, count=1)
        box.append(ds.Message(len(box) + 1, raw.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n"), datetime.datetime.now().astimezone(), []))
        told = [i for i in list(s.idle) if i.folder is box]
        for i in told: i.say(f"* {len(box)} EXISTS")
        return len(told)
    return deliver

def add_account(store):
    settings = {"mailHistory": "all", "download": "messages", "security": {"signingFingerprint": "", "signByDefault": False, "requireEncryption": False, "recipientKeys": {}},
                "connection": {"incomingSecurity": "none", "smtpSecurity": "none", "trustedCertificatePem": "", "certificateExceptions": [], "proxy": {"use": "app"}, "incomingLogin": "automatic", "smtpLogin": "automatic"}}
    c = sqlite3.connect(store); c.execute("PRAGMA foreign_keys = ON")
    c.execute("INSERT INTO accounts (id, email, name, display_name, provider, auth_kind, mail_protocol, username, incoming_host, incoming_port, smtp_host, smtp_port, created_at, settings_json, sort_order)"
              " VALUES (1, 'testuser@flectar.test', 'Test', 'Test User', 'generic', 'password', 'imap', ?, '127.0.0.1', ?, '127.0.0.1', ?, ?, ?, 0)", (NAME, PORT, PORT + 1, int(time.time() * 1000), json.dumps(settings)))
    c.execute("INSERT OR REPLACE INTO app_settings VALUES ('settings', ?)", (json.dumps({"theme": "light", "undoSendSeconds": 10, "loadRemoteImages": False, "closeToTray": True}),)); c.commit(); c.close()

def contacts(store):
    """600 people, every second one with a photo of 240x240."""
    r = random.Random(7); ck = lambda k, x: struct.pack(">I", len(x)) + k + x + struct.pack(">I", zlib.crc32(k + x)); db = sqlite3.connect(store)
    first = "Anna Bruno Carla David Elena Felix Greta Hugo Irene Jonas Klara Louis Marta Nils Olga Paul Rosa Simon Tessa Viktor".split()
    last = "Adler Berger Costa Dupont Engel Fischer Garcia Hansen Ivanov Jansen Keller Lopez Meyer Novak Olsen Peters Quinn Rossi Schmidt Torres Ulrich Vogel Weber Xu Young Zeller Arndt Brandt Conti Duval".split()
    for i in range(600):
        f, l = first[i % 20], last[i // 20]; n, e = f"{f} {l}", f"{f}.{l}@example.org".lower(); h = None; tel = f"+49 30 {100000 + i}"
        if i % 2 == 0:
            a, b, c = (r.randrange(60, 220) for _ in range(3)); rows = b"".join(b"\0" + bytes(v for x in range(240) for v in ((a + x // 6) & 255, (b + y // 6) & 255, (c + x * y // 900) & 255)) for y in range(240))
            png = b"\x89PNG\r\n\x1a\n" + ck(b"IHDR", struct.pack(">IIBBBBB", 240, 240, 8, 2, 0, 0, 0)) + ck(b"IDAT", zlib.compress(rows, 6)) + ck(b"IEND", b""); h = hashlib.sha256(png).hexdigest(); db.execute("insert or ignore into contact_photos(hash,bytes) values(?,?)", (h, png))
        doc = f"BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pb-{i}\r\nFN:{n}\r\nN:{l};{f};;;\r\nEMAIL;TYPE=WORK:{e}\r\nTEL;TYPE=CELL:{tel}\r\nORG:Example {l}\r\nEND:VCARD\r\n"
        c = db.execute("insert into contact_entries(document,name,email,phone,company,job_title,website,birthday,postal_address,notes,tags,folded,photo_hash,uid) values(?,?,?,?,?,'','','','','','',?,?,?)", (doc, n, e, tel, f"Example {l}", f"{n} example {l} {e}".lower(), h, f"pb-{i}")).lastrowid
        db.execute("insert into contact_values values(?,5,'EMAIL',?,'WORK',100)", (c, e)); db.execute("insert into contact_values values(?,6,'TEL',?,'CELL',100)", (c, tel))
    db.commit(); db.close()
def ask(sql, *v):
    try:
        c = sqlite3.connect(f"file:{DATA / 'flectar-mail.db'}?mode=ro", uri=True, timeout=5)
        try: return c.execute(sql, v).fetchall()
        finally: c.close()
    except sqlite3.Error: return []

