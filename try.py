"""try.py CASE OUT TRIAL_EXE NORMAL_EXE : the trial of Gmail's older mail over IMAP on a Windows that is thrown away, against a made-up Gmail on this
machine and beside a normal Flectar Mail with a profile of its own. CASE cut: the connection ends once among the headers and once among the texts, the
normal app runs meanwhile. CASE cap: the day's cap is reached early and the app is killed and started again, the normal app is closed meanwhile."""
import datetime, hashlib, importlib.util, json, os, random, re, shutil, sqlite3, subprocess, sys, threading, time, winreg
from pathlib import Path
HERE = Path(__file__).resolve().parent; sys.path.insert(0, str(HERE))
import demo_server as ds, winproc as p, generate_mailbox as made
CASE, OUT, TRIAL, NORMAL = sys.argv[1], Path(sys.argv[2]).resolve(), Path(sys.argv[3]).resolve(), Path(sys.argv[4]).resolve(); OUT.mkdir(parents=True, exist_ok=True)
ROAM, LOCAL = Path(os.environ["APPDATA"]), Path(os.environ["LOCALAPPDATA"]); BEGAN = time.monotonic(); BAD = []; NAMES = "gmail.googleapis.com oauth2.googleapis.com www.googleapis.com people.googleapis.com imap.gmail.com smtp.gmail.com".split()
REPORTS = [Path.home() / "Desktop" / f"Flectar Mail test report{n}.txt" for n in ("", " 2", " 3")]
def say(*a): print(f"{time.monotonic() - BEGAN:6.1f}", *a, flush=True)
def check(ok, what): say("ok  " if ok else "FAIL", what); ok or BAD.append(what)
def run(*a): r = subprocess.run([str(x) for x in a], capture_output=True, text=True, errors="replace"); return r.returncode, r.stdout + r.stderr

# --- certificates made on this machine for this run, and the names that lead here
def certificates():
    d = OUT.parent / "cert"; d.mkdir(exist_ok=True); ssl = shutil.which("openssl") or r"C:\Program Files\Git\usr\bin\openssl.exe"
    (d / "ext").write_text("basicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\nsubjectAltName=" + ",".join("DNS:" + n for n in NAMES))
    (d / "conf").write_text("[req]\ndistinguished_name=dn\nx509_extensions=ca\n[dn]\n[ca]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n")
    for a in (["req", "-config", d / "conf", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", d / "ca-key.pem", "-out", d / "ca.pem", "-days", "2", "-subj", "/CN=Throwaway test"],
              ["req", "-config", d / "conf", "-newkey", "rsa:2048", "-nodes", "-keyout", d / "server-key.pem", "-out", d / "req.pem", "-subj", "/CN=gmail.googleapis.com"],
              ["x509", "-req", "-in", d / "req.pem", "-CA", d / "ca.pem", "-CAkey", d / "ca-key.pem", "-set_serial", "2", "-days", "2", "-extfile", d / "ext", "-out", d / "server.pem"]):
        code, text = run(ssl, *a)
        if code: sys.exit(text)
    code, text = run("certutil", "-addstore", "Root", d / "ca.pem")
    if code: sys.exit(text)
    with open(r"C:\Windows\System32\drivers\etc\hosts", "a") as f: f.write("\n" + "".join(f"127.0.0.2 {n}\n" for n in NAMES))
    run("ipconfig", "/flushdns"); return d

# --- the mailbox
def mailbox(inbox, odd):
    box = OUT.parent / "mailbox"; random.seed(20261103); g = made.Generator(20261103, time.time() - 86400 * 3); archive, sent, label = inbox // 3, inbox // 10, 20
    g.write_folder(box, 0, inbox); g.write_folder(box / ".Archive", inbox, archive); g.write_folder(box / ".Sent", inbox + archive, sent); g.write_folder(box / ".Secretlabel", inbox + archive + sent, label)
    for f in (".Drafts", ".Trash", ".Junk"):
        for n in ("cur", "new", "tmp"): (box / f / n).mkdir(parents=True, exist_ok=True)
    if odd: say("odd ones", run(sys.executable, "-I", HERE / "odd_box.py", box)[1].strip())
    return box, sum(1 for f in box.rglob("*") if f.is_file())
def content(f):
    try: return hashlib.sha256(f.read_bytes()).hexdigest()
    except PermissionError: return "locked by the running app"
def tree(folder): return {str(f.relative_to(folder)): (content(f), f.stat().st_size) for f in sorted(folder.rglob("*")) if f.is_file()} if folder.exists() else {}
def changed(old, new): return sorted(k for a, b in zip(old, new) for k in a.keys() | b.keys() if a.get(k) != b.get(k))

# --- the apps
class Live(ds.Session):
    def do_idle(self, rest, by_uid): self.say("+ idling"); self.rfile.readline()
def imap_server():
    g = made.Generator(7, time.time() - 86400 * 3); boxes = {"Drafts": [], "Trash": [], "Junk": []}; mails = sorted((g.message(i) for i in range(60)), key=lambda x: x[0])
    boxes["INBOX"] = [ds.Message(uid, raw.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n"), datetime.datetime.fromtimestamp(sent).astimezone(), ["\\Seen"]) for uid, (sent, raw, flags) in enumerate(mails, 1)]
    s = ds.Server(14143, {"testuser": boxes}, {"Junk": r"\Junk", "Trash": r"\Trash", "Drafts": r"\Drafts"}, "made-up", str(OUT / "imap.log")); s.RequestHandlerClass = Live; threading.Thread(target=s.serve_forever, daemon=True).start()
class App:
    def __init__(self, label, exe, folder, title): self.label, self.exe, self.data, self.cache, self.title, self.p, self.n = label, exe, ROAM / folder, LOCAL / folder, title, None, 0
    def start(self, **env):
        self.n += 1; self.p = subprocess.Popen([str(self.exe)], cwd=self.exe.parent, stdin=subprocess.DEVNULL, stdout=open(OUT / f"{self.label}-{self.n}.out", "wb"), stderr=subprocess.STDOUT, env={**os.environ, "RUST_BACKTRACE": "1", **env}); say(self.label, "started, process", self.p.pid)
    def end(self): run("taskkill", "/F", "/PID", self.p.pid); self.p.wait(20); time.sleep(1.5)
    def close(self):
        p.u.PostMessageW(self.window()[0], 0x10, 0, 0)
        try: self.p.wait(30); say(self.label, "closed by its window, code", self.p.returncode)
        except subprocess.TimeoutExpired: say(self.label, "did not close by its window"); self.end()
        time.sleep(3)
    def ask(self, sql):
        try:
            c = sqlite3.connect(f"file:{self.data / 'flectar-mail.db'}?mode=ro", uri=True, timeout=5)
            try: return c.execute(sql).fetchall()
            finally: c.close()
        except sqlite3.Error: return []
    def one(self, sql): return (self.ask(sql) or [(0,)])[0][0]
    def window(self):
        h = p.window(self.p.pid)[0]
        if not h: return None
        t = p.ctypes.create_unicode_buffer(100); p.u.GetWindowTextW(h, t, 100); return h, t.value
    def first(self, account, secret):
        """A start without an account, then the account in its store and the made-up sign-in in Windows' own place."""
        self.start(); end = time.monotonic() + 60
        while not (self.one("SELECT count(*) FROM labels") and (self.data / "keyring.json").exists() and self.window()) and time.monotonic() < end: time.sleep(.3)
        time.sleep(3); w = self.window(); check(w and w[1] == self.title, f"{self.label}: the window's title is {w and w[1]!r}"); p.picture(OUT / f"{self.label}-0-first.png"); self.end()
        service = json.loads((self.data / "keyring.json").read_text())["service"]; say(self.label, "service", service[:22] + "…")
        c = sqlite3.connect(self.data / "flectar-mail.db"); cols = {r[1] for r in c.execute("PRAGMA table_info(accounts)")}; row = {k: v for k, v in account.items() if k in cols}
        c.execute(f"INSERT INTO accounts ({','.join(row)}) VALUES ({','.join('?' * len(row))})", list(row.values())); c.execute("INSERT OR REPLACE INTO app_settings VALUES ('settings', ?)", (json.dumps(dict(theme="light", undoSendSeconds=10, keepRunningOnClose=False, showTrayIcon=True, startInBackground=False)),)); c.commit(); c.close()
        p.password(service, *secret); return service
def account(**more):
    s = {"mailHistory": "all", "download": "messages", "security": {"signingFingerprint": "", "signByDefault": False, "requireEncryption": False, "recipientKeys": {}},
         "connection": {"incomingSecurity": more.pop("security"), "smtpSecurity": more.pop("smtp"), "trustedCertificatePem": "", "certificateExceptions": [], "proxy": {"use": "app"}, "incomingLogin": "automatic", "smtpLogin": "automatic"}}
    return dict(id=1, email="testuser@flectar.test", name="Test", display_name="Test User", created_at=int(time.time() * 1000), settings_json=json.dumps(s), sort_order=0, sync_state="idle", **more)

# --- what an installed app has on this machine
def registry():
    out = {}
    def walk(path):
        try: k = winreg.OpenKey(winreg.HKEY_CURRENT_USER, path)
        except OSError: return
        with k:
            subs, vals, _ = winreg.QueryInfoKey(k)
            for i in range(vals): n, v, t = winreg.EnumValue(k, i); out[path, n] = v
            out[path, None] = "key"
            for s in [winreg.EnumKey(k, i) for i in range(subs)]: walk(path + "\\" + s)
    for top in (r"Software\Classes", r"Software\Microsoft\Windows\CurrentVersion\Run", r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved", r"Software\Clients", r"Software\RegisteredApplications"): walk(top)
    return {k: v for k, v in out.items() if "flectar" in f"{k}{v}".lower() or "9C3D5A17" in str(k).upper()}
def signs(): return sorted(set(re.findall(r"\d+:\S*\.flectar-mail\S*", run("cmdkey", "/list")[1])))
def of_test(x): return "test" in str(x).lower() or "9C3D5A17" in str(x).upper()

# --- the run
def stand_in(cert, box, **env):
    log = OUT / "gmail.log"; e = {**os.environ, "ADDR": "127.0.0.2", "CERT": str(cert), "DELAY": "40", "PYTHONUTF8": "1", **env}
    s = subprocess.Popen([sys.executable, "-I", str(HERE / "gmail.py"), str(box), str(log)], env=e, stdout=open(OUT / "gmail.out", "w"), stderr=open(OUT / "gmail.err", "w")); end = time.monotonic() + 60
    while "ready" not in (OUT / "gmail.out").read_text() and time.monotonic() < end and s.poll() is None: time.sleep(.2)
    if "ready" not in (OUT / "gmail.out").read_text(): sys.exit((OUT / "gmail.err").read_text())
    return s
def wait_for(app, what, test, limit):
    end = time.monotonic() + limit; told = 0
    while time.monotonic() < end:
        if test(): return True
        if app.p.poll() is not None: check(False, f"{app.label} ended by itself, code {app.p.returncode}"); return False
        if time.monotonic() - told > 20: told = time.monotonic(); say("  ", what, "waits:", app.one("SELECT count(*) FROM messages"), "headers", app.one("SELECT count(*) FROM messages WHERE body_state <> 'none'"), "texts")
        time.sleep(.5)
    check(False, f"{what} within {limit} s"); return False
def report(): return next((f for f in reversed(REPORTS) if f.exists()), None)
def finished(): f = report(); return bool(f and "The test is finished" in f.read_text(errors="replace"))

p.screen(1920, 1080); cert = certificates(); box, N = mailbox(*((560, True) if CASE == "cut" else (220, False))); before_box = tree(box); say(N, "messages"); imap_server()
normal = App("normal", NORMAL, "flectar-mail", "Flectar Mail"); trial = App("trial", TRIAL, "flectar-mail-test", "Flectar Mail test")
if CASE == "dry":  # only this script and the made-up Gmail, with the app that is out already
    s = stand_in(cert, box); trial = App("trial", NORMAL, "flectar-mail", "Flectar Mail"); trial.first(account(provider="gmail", auth_kind="oauth2", mail_protocol="gmail", username="testuser@flectar.test", incoming_host="imap.gmail.com", incoming_port=993, smtp_host="smtp.gmail.com", smtp_port=465, security="tls", smtp="tls"), ("1:oauth_bundle", json.dumps(dict(version=1, refresh_token="made-up-trial", client_id="made-up.apps.googleusercontent.com"))))
    trial.start(); wait_for(trial, "200 headers", lambda: trial.one("SELECT count(*) FROM messages") >= 200, 200); time.sleep(3); p.picture(OUT / "dry.png"); say(registry(), signs(), trial.ask("SELECT sync_state, sync_error FROM accounts")); trial.end(); s.kill()
    say((OUT / "gmail.err").read_text()[-3000:], (OUT / "gmail.log").read_text()[-3000:], (OUT / "gmail.log.idle").read_text()[-1000:]); sys.exit(bool(BAD))
normal.first(account(provider="generic", auth_kind="password", mail_protocol="imap", username="testuser", incoming_host="127.0.0.1", incoming_port=14143, smtp_host="127.0.0.1", smtp_port=14144, security="none", smtp="none"), ("1:password", "made-up"))
normal.start(); wait_for(normal, "normal app's mail", lambda: normal.one("SELECT count(*) FROM messages WHERE body_state = 'cached'") >= 60, 120); time.sleep(5)
if CASE == "cap": normal.close()
mine = (tree(normal.data), tree(normal.cache)); reg, sig = registry(), signs(); say("registry entries of the normal app", len(reg), "sign-ins", sig); check(not any(map(of_test, reg)) and not any("-test-" in s for s in sig), "nothing of the test is there before")
s = stand_in(cert, box, DROP="4,20" if CASE == "cut" else ""); env = {"FLECTAR_TRIAL_GMAIL_DAY_MB": "1"} if CASE == "cap" else {}
service = trial.first(account(provider="gmail", auth_kind="oauth2", mail_protocol="gmail", username="testuser@flectar.test", incoming_host="imap.gmail.com", incoming_port=993, smtp_host="smtp.gmail.com", smtp_port=465, security="tls", smtp="tls"), ("1:oauth_bundle", json.dumps(dict(version=1, refresh_token="made-up-trial", client_id="made-up.apps.googleusercontent.com"))))
check(service.startswith("flectar-mail-test-"), "the sign-in has a name of its own"); [f.unlink() for f in REPORTS if f.exists()]
trial.start(**env); texts = lambda: trial.one("SELECT count(*) FROM messages WHERE body_state <> 'none'"); heads = lambda: trial.one("SELECT count(*) FROM messages")
wait_for(trial, "first headers", lambda: heads() > 0, 90); time.sleep(3); p.picture(OUT / "trial-1-headers.png")
idle = lambda: (OUT / "gmail.log.idle").read_text().splitlines()
if wait_for(trial, "headers", lambda: heads() >= N, 900): say("all headers"); wait_for(trial, "some texts", lambda: texts() >= (60 if CASE == "cap" else 150), 600); p.picture(OUT / "trial-2-texts.png")
if CASE == "cap":
    wait_for(trial, "texts through the API after the cap", lambda: texts() >= 110, 600); had = texts(); used = trial.ask("SELECT SUM(bytes) FROM trial_gmail_imap"); trial.end(); mark = time.time(); say("killed with", had, "texts, bytes counted", used); check((used or [(0,)])[0][0] <= 1_000_000, "the bytes counted stay below the cap")
    trial.start(**env); time.sleep(20); check(texts() >= had and heads() >= N, "all is still there after the start")
done = wait_for(trial, "the end", finished, 1800); time.sleep(3); p.picture(OUT / "trial-3-end.png")
rows = trial.ask("SELECT count(*), count(DISTINCT gm_msgid), count(DISTINCT message_id), sum(body_state = 'cached') FROM messages"); say("messages, different Gmail ids, Message-IDs, texts", rows); check(done and rows and rows[0] == (N, N, N, N), "all messages with their texts are there, none twice")
check(trial.ask("SELECT sync_state, sync_error FROM accounts") == [("idle", None)], "the account is at rest without an error"); say("bytes counted", trial.ask("SELECT SUM(bytes) FROM trial_gmail_imap"))

# --- what the server saw
log = [l.split(" ") for l in (OUT / "gmail.log").read_text().splitlines()]; calls = [l for l in log if len(l) > 6]; il = idle(); short = lambda l: re.sub(r"[?/&=].*", "", re.sub(r"^[^/]*/", "", l[4])) or l[4][:30]
from collections import Counter
say("API", dict(Counter((l[3], short(l)) for l in calls))); say("IMAP", dict(Counter(re.sub(r"\d+ messages.*", "", l.split(" IMAP ")[1])[:44] for l in il)))
check(all(l[3] == "GET" or "/token" in l[4] or "/batch" in l[4] for l in calls), "no request of the API changes anything"); check(not any(re.search(r"\b(SELECT|STORE|APPEND|COPY|MOVE|EXPUNGE|CREATE|DELETE|RENAME)\b", l.split(" IMAP ")[1].upper()) for l in il), "no command of IMAP can change anything"); check(tree(box) == before_box, "the mailbox is as before")
heads_imap = sum(int(re.search(r"FETCH (\d+)", l)[1]) for l in il if "FETCH" in l and "X-GM-THRID" in l); say("headers over IMAP", heads_imap, "| texts and parts over IMAP", sum(int(re.search(r"FETCH (\d+)", l)[1]) for l in il if "FETCH" in l and "X-GM-THRID" not in l), "| headers through the API", sum(int(l[5]) for l in calls if l[4].endswith("/batch")), "| texts through the API", sum("format=full" in " ".join(l) for l in calls)); say("connection cut", sum("CUT" in l for l in il), "times"); check(CASE != "cut" or sum("CUT" in l for l in il) == 2, "both cuts took place")
if CASE == "cap": after = [l for l in il if float(l.split(" ")[0]) > mark and "FETCH" in l and "(UID X-GM-MSGID)" not in l]; check(not after, f"no headers or texts over IMAP after the start, as the day's bytes are kept ({len(after)})"); sent = sum(int(m[1]) for l in il for m in [re.search(r"messages (\d+) bytes", l)] if m); say("bytes that the server sent", sent); check(sent <= 1_000_000, "what the server sent stays below the cap")

[shutil.copy(f, OUT / f.name) for f in trial.data.glob("flectar-mail.db*")]  # made-up mail, to look into what differs
# --- the report
reps = [f for f in REPORTS if f.exists()]; [shutil.copy(f, OUT / f.name) for f in reps]; text = "\n".join(f.read_text(errors="replace") for f in reps); say("reports", len(reps)); print(text, flush=True)
words = {"flectar.test", "testuser", "made-up", "secretlabel", "googleusercontent", "bearer"} | {w.lower() for n, a in made.SENDERS for w in (a, n)} | {r[0].lower() for r in trial.ask("SELECT DISTINCT subject FROM messages WHERE length(subject) > 4")}
found = [w for w in words if w in text.lower()]; check(not found, f"nothing of the mail or the account is in the report {found[:5]}"); check(not re.search(r"\b[0-9a-f]{16}\b", text), "no ids of messages in the report"); check(text.rstrip().endswith("The test is finished. You can close Flectar Mail test."), "the report's last line says that it is finished")

# --- the normal app
if CASE == "cap": check(not (d := changed(mine, (tree(normal.data), tree(normal.cache)))), f"the normal app's folders are the same byte for byte {d}")
else:
    now = (tree(normal.data), tree(normal.cache)); check(normal.p.poll() is None and bool(normal.window()), "the normal app still runs with its window"); say("files of its own that it wrote", changed(mine, now)); check(normal.one("SELECT count(*) FROM messages") == 60 and normal.one("SELECT count(*) FROM accounts") == 1, "its mail and its account are as before")
r2, s2 = registry(), signs(); check({k: v for k, v in r2.items() if not of_test((k, v))} == reg and [x for x in s2 if "-test-" not in x] == sig, "the normal app's registry entries and sign-in are as before"); say("the test's own", [k for k in r2 if of_test(k) or of_test(r2[k])], [x[:40] for x in s2 if "-test-" in x])

# --- taking it away
code, text = run("cmd", "/c", str(TRIAL.parent / "Remove Flectar Mail test.cmd"), "/quiet"); say("removal", code, text.strip()); time.sleep(1); check(code == 0 and trial.p.poll() is not None, "the removal ends the test app")
r3, s3 = registry(), signs(); check(not trial.data.exists() and not trial.cache.exists(), "its folders are gone"); check(r3 == reg and s3 == sig, f"nothing of it is left in the registry or the sign-ins {[k for k in r3 if k not in reg]} {[x for x in s3 if x not in sig]}")
if CASE == "cap": check(not (d := changed(mine, (tree(normal.data), tree(normal.cache)))), f"the normal app's folders are still the same {d}")
else: check(normal.p.poll() is None, "the normal app still runs"); normal.end()
s.kill(); say("err", (OUT / "gmail.err").read_text()[-1500:]); print("\nFAILED:\n  " + "\n  ".join(BAD) if BAD else "\nall well"); sys.exit(bool(BAD))
