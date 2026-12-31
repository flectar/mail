"""made.py : the made-up mailbox of docs/performance.md with a newsletter, a message with one phone photo and one with four on top (one usual message above them), an account for it and 600 contacts.
The same for Windows and the Mac. All mail and all people are made up."""
import base64, datetime, email.utils, hashlib, importlib.util, json, os, random, re, sqlite3, struct, sys, time, zlib
from pathlib import Path
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import demo_server as ds
PORT, NAME, WORD = 14143, "testuser", "made-up"; OUT = DATA = PHOTOS = None; COUNT = 864
class Live(ds.Session):
    def do_idle(self, rest, by_uid):
        self.say("+ idling"); self.server.idle.append(self)
        try: self.rfile.readline()
        finally: self.server.idle.remove(self)
def crlf(b): return b.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n")
def photo_mail(files, subject, mid, when):
    body = '<html><head></head><body dir="auto"><div>Photos from today</div>' + "".join(f'<div><br></div><div><img src="cid:p{i}@phone" alt="IMG_{i}.jpg"></div>' for i in range(len(files))) + "<div><br></div><div>See you soon</div></body></html>"
    t = f'From: Ana Ruiz <ana@example.org>\nTo: testuser@flectar.test\nSubject: {subject}\nDate: {email.utils.formatdate(when, True)}\nMessage-ID: <{mid}@example.org>\nMIME-Version: 1.0\nContent-Type: multipart/related; type="text/html"; boundary="r1"\n\n--r1\nContent-Type: text/html; charset=utf-8\n\n{body}\n'
    for i, f in enumerate(files): t += f"--r1\nContent-Type: image/jpeg; name=IMG_{i}.jpg\nContent-Disposition: inline; filename=IMG_{i}.jpg\nContent-Transfer-Encoding: base64\nContent-ID: <p{i}@phone>\n\n{base64.encodebytes(f.read_bytes()).decode()}"
    return crlf((t + "--r1--\n").encode())
def mailbox():
    spec = importlib.util.spec_from_file_location("made", Path(__file__).with_name("generate-benchmark-mailbox.py")); m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
    now = time.time(); random.seed(20261103); make = m.Generator(20261103, now - 86400 * 8); boxes = {"Drafts": [], "Trash": [], "Junk": []}; at = 0; news = None; date = lambda t: datetime.datetime.fromtimestamp(t).astimezone()
    for name, count in (("INBOX", 600), ("Archive", 200), ("Sent", 60)):
        mails = sorted((make.message(i) for i in range(at, at + count)), key=lambda x: x[0]); at += count
        if name == "INBOX": news = next(raw for _, raw, _ in reversed(mails) if b"\nSubject: Rust Weekly:" in raw)
        boxes[name] = [ds.Message(uid, crlf(raw), date(sent), ["\\Seen"] + (["\\Flagged"] if "F" in flags else [])) for uid, (sent, raw, flags) in enumerate(mails, 1)]
    box = boxes["INBOX"]; day = now - 86400 * 1.5; news = re.sub(rb"(?m)^Date: .*$", b"Date: " + email.utils.formatdate(day, True).encode(), news, count=1); news = re.sub(rb"(?mi)^Message-ID: .*$", b"Message-ID: <newest-newsletter@example.org>", news, count=1)
    p = sorted(PHOTOS.glob("*.jpg")); usual_mail = f"From: Ben Ortiz <ben@example.org>\nTo: testuser@flectar.test\nSubject: Plan for the kitchen\nDate: {email.utils.formatdate(day + 1800, True)}\nMessage-ID: <kitchen@example.org>\nContent-Type: text/plain\n\nHello,\n\nthe plan is ready. We can talk about it on Friday.\n\nBen\n"
    for i, raw in enumerate((crlf(news), photo_mail(p[:1], "One photo from the phone", "phone1", day + 600), photo_mail(p[:4], "Four photos from the phone", "phone4", day + 1200), crlf(usual_mail.encode()))): box.append(ds.Message(len(box) + 1, raw, date(day + 600 * i), ["\\Seen"]))
    s = ds.Server(PORT, {NAME: boxes}, {"Sent": r"\Sent", "Archive": r"\Archive", "Junk": r"\Junk", "Trash": r"\Trash", "Drafts": r"\Drafts"}, WORD, str(OUT / "server.log")); s.RequestHandlerClass = Live; s.idle = []; s.start(); usual = len(box)
    def deliver(i):
        raw = f"From: Nora Lind <nora@example.org>\r\nTo: testuser@flectar.test\r\nSubject: Arrived while hidden {i}\r\nDate: {email.utils.formatdate(day + 3600 + i, True)}\r\nMessage-ID: <hidden-{i}@example.org>\r\nContent-Type: text/plain\r\n\r\nThis came in while the window was hidden.\r\n".encode()
        box.append(ds.Message(len(box) + 1, raw, date(day + 3600 + i), [])); told = [x for x in list(s.idle) if x.folder is box]
        for x in told: x.say(f"* {len(box)} EXISTS")
        return len(told)
    def undo(): del box[usual:]
    def gone():
        i = len(box) - 2; del box[i]; told = [x for x in list(s.idle) if x.folder is box]
        for x in told: x.say(f"* {i + 1} EXPUNGE")
        return len(told)
    globals()["gone"] = gone; kept = list(box); globals()["again"] = lambda: box.__setitem__(slice(None), kept)
    return deliver, undo
def add_account(store):
    settings = {"mailHistory": "all", "download": "messages", "security": {"signingFingerprint": "", "signByDefault": False, "requireEncryption": False, "recipientKeys": {}},
                "connection": {"incomingSecurity": "none", "smtpSecurity": "none", "trustedCertificatePem": "", "certificateExceptions": [], "proxy": {"use": "app"}, "incomingLogin": "automatic", "smtpLogin": "automatic"}}
    c = sqlite3.connect(store); c.execute("PRAGMA foreign_keys = ON")
    c.execute("INSERT INTO accounts (id, email, name, display_name, provider, auth_kind, mail_protocol, username, incoming_host, incoming_port, smtp_host, smtp_port, created_at, settings_json, sort_order)"
              " VALUES (1, 'testuser@flectar.test', 'Test', 'Test User', 'generic', 'password', 'imap', ?, '127.0.0.1', ?, '127.0.0.1', ?, ?, ?, 0)", (NAME, PORT, PORT + 1, int(time.time() * 1000), json.dumps(settings)))
    c.execute("INSERT OR REPLACE INTO app_settings VALUES ('settings', ?)", (json.dumps({"theme": "light", "undoSendSeconds": 10, "loadRemoteImages": False, "keepRunningOnClose": True, "showTrayIcon": True, "startInBackground": False}),)); c.commit(); c.close()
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
