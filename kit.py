"""Installs a setup, puts the app into the tray and runs the next setup over it."""
import ctypes, hashlib, json, os, re, shutil, sqlite3, subprocess, sys, time
from ctypes import wintypes as w
from pathlib import Path
from PIL import ImageGrab

OUT = Path(os.environ.get("OUT", "out")).resolve(); OUT.mkdir(parents=True, exist_ok=True)
HERE = Path(os.environ["LOCALAPPDATA"]) / "Programs" / "Flectar Mail"
EXE = HERE / "flectar-mail.exe"
DATA = Path(os.environ["APPDATA"]) / "flectar-mail"
u = ctypes.WinDLL("user32", use_last_error=True); k = ctypes.WinDLL("kernel32", use_last_error=True); rm = ctypes.WinDLL("rstrtmgr")
ENUM = ctypes.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
u.EnumWindows.argtypes = u.EnumThreadWindows.argtypes = [ENUM, w.LPARAM]
u.EnumChildWindows.argtypes = [w.HWND, ENUM, w.LPARAM]
u.GetWindowThreadProcessId.argtypes = [w.HWND, ctypes.POINTER(w.DWORD)]
u.IsWindowVisible.argtypes = u.IsWindowEnabled.argtypes = [w.HWND]
u.GetClassNameW.argtypes = u.GetWindowTextW.argtypes = [w.HWND, w.LPWSTR, ctypes.c_int]
u.GetWindowLongW.argtypes = [w.HWND, ctypes.c_int]
u.GetWindow.argtypes = [w.HWND, w.UINT]; u.GetWindow.restype = w.HWND
u.PostMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]
u.SetForegroundWindow.argtypes = [w.HWND]
u.SendMessageTimeoutW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM, w.UINT, w.UINT, ctypes.POINTER(ctypes.c_size_t)]
k.OpenProcess.restype = w.HANDLE; k.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
k.QueryFullProcessImageNameW.argtypes = [w.HANDLE, w.DWORD, w.LPWSTR, ctypes.POINTER(w.DWORD)]
k.CloseHandle.argtypes = [w.HANDLE]
T0 = time.monotonic()


def say(*words): print(f"{time.monotonic() - T0:7.1f}", *words, flush=True)


def path_of(pid):
    h = k.OpenProcess(0x1000, False, pid)
    if not h: return None
    b = ctypes.create_unicode_buffer(1024); n = w.DWORD(1024); ok = k.QueryFullProcessImageNameW(h, 0, b, ctypes.byref(n)); k.CloseHandle(h)
    return b.value if ok else None


def processes(name="flectar-mail"):
    out = subprocess.run(["tasklist", "/fo", "csv", "/nh"], capture_output=True, text=True).stdout
    return [int(l.split('","')[1]) for l in out.splitlines() if l.lower().startswith(f'"{name}')]


def windows(pid=None):
    found = []
    def each(h, _):
        p = w.DWORD(); u.GetWindowThreadProcessId(h, ctypes.byref(p))
        if pid is None or p.value == pid:
            c = ctypes.create_unicode_buffer(256); u.GetClassNameW(h, c, 256); t = ctypes.create_unicode_buffer(256); u.GetWindowTextW(h, t, 256)
            found.append((h, c.value, t.value, bool(u.IsWindowVisible(h)), bool(u.GetWindowLongW(h, -20) & 0x80), p.value))
        return True
    u.EnumWindows(ENUM(each), 0)
    return found


def main_windows(pid): return [x for x in windows(pid) if x[3] and not x[4] and not u.GetWindow(x[0], 4)]


def clean():
    for pid in processes() + processes("flectar-mail-") : subprocess.run(["taskkill", "/f", "/pid", str(pid)], capture_output=True)
    time.sleep(1)
    un = HERE / "unins000.exe"
    if un.exists():
        subprocess.run([str(un), "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"]); time.sleep(3)
    shutil.rmtree(HERE, ignore_errors=True); shutil.rmtree(DATA, ignore_errors=True)


def setup(file, *args, name="setup", wait=True):
    log = OUT / f"{name}.log"; start = time.monotonic()
    p = subprocess.Popen([str(file), f"/LOG={log}", "/LOGCLOSEAPPLICATIONS", "/NORESTART", *args])
    if not wait: return p
    try: code = p.wait(180)
    except subprocess.TimeoutExpired:
        shot(f"{name}-hangs"); p.kill(); code = "none after 180 s"
    say(f"{name}: exit code {code} after {time.monotonic() - start:.0f} s"); tell(name)
    return code


def tell(name):
    log = OUT / f"{name}.log"
    if log.exists():
        for line in log.read_text("utf-8", "replace").splitlines():
            if re.search(r"RestartManager|Shutting down|shut down|Restart|restart|MsgBox|Message box|User chose|failed|error|abort|Retry|Exception|PrepareTo|ours:|exit code|DeleteFile", line, re.I) and "Need to restart" not in line: print("        |", line[:230])


def version():
    if not EXE.exists(): return "no program"
    return hashlib.sha256(EXE.read_bytes()).hexdigest()[:8]


def start(*args, tray=True, exe=None, **settings):
    """The app with a profile of its own, in the tray or with its window."""
    exe = exe or EXE; db = DATA / "flectar-mail.db"
    if not db.exists():
        p = subprocess.Popen([str(exe)]); wait_for(lambda: db.exists() and main_windows(p.pid), 60); time.sleep(5); p.kill(); p.wait(); time.sleep(1)
        con = sqlite3.connect(db); row = con.execute("select value from app_settings where key='settings'").fetchone()
        value = json.loads(row[0]) if row else {"undoSendSeconds": 10}
        value.update(dict(theme="light", keepRunningOnClose=True, showTrayIcon=True), **settings)
        con.execute("insert or replace into app_settings (key, value) values ('settings', ?)", (json.dumps(value),))
        con.execute("insert into accounts (mail_protocol, created_at) values ('local', ?)", (int(time.time() * 1000),)); account = con.execute("select max(id) from accounts").fetchone()[0]
        try: con.execute("insert into folders (account_id, path, name, delimiter, role, detected_role) values (?, 'Trash', 'Trash', '/', 'trash', 'trash')", (account,))
        except sqlite3.Error as e: say("folder:", e)
        con.commit(); con.close()
    p = subprocess.Popen([str(exe), *args]); wait_for(lambda: main_windows(p.pid), 60); time.sleep(6)
    if tray:
        for x in main_windows(p.pid): u.PostMessageW(x[0], 0x10, 0, 0)
        wait_for(lambda: not main_windows(p.pid), 20); time.sleep(2)
    say("the app runs" if p.poll() is None else f"THE APP ENDED {p.returncode}", p.pid, "in the tray" if not main_windows(p.pid) else "with its window")
    return p


def wait_for(what, seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if (got := what()): return got
        time.sleep(0.3)


def state(old=None):
    pids = processes()
    say("  program", version(), "| the old process", "none" if old is None else "still runs" if old.poll() is None else f"ended {old.returncode}", "| processes", [(p, "window" if main_windows(p) else "tray", path_of(p)) for p in pids])


def shot(name): ImageGrab.grab(all_screens=True).save(OUT / f"{name}.png")


class Unique(ctypes.Structure): _fields_ = [("pid", w.DWORD), ("time", w.FILETIME)]
class Info(ctypes.Structure): _fields_ = [("process", Unique), ("app", w.WCHAR * 256), ("service", w.WCHAR * 64), ("type", ctypes.c_int), ("status", w.ULONG), ("session", w.DWORD), ("restartable", w.BOOL)]
CALLBACK = ctypes.WINFUNCTYPE(None, w.UINT)


def manager(*files, close=None):
    """What Restart Manager says about the programs that use the files, and with `close` what its shutdown does."""
    h = w.DWORD(); key = ctypes.create_unicode_buffer(64); rm.RmStartSession(ctypes.byref(h), 0, key)
    names = (w.LPCWSTR * len(files))(*map(str, files)); rm.RmRegisterResources(h, len(files), names, 0, None, 0, None)
    def listed():
        need, n, why = w.UINT(), w.UINT(10), w.DWORD(); infos = (Info * 10)()
        r = rm.RmGetList(h, ctypes.byref(need), ctypes.byref(n), infos, ctypes.byref(why))
        return r, why.value, [(i.process.pid, i.app, "type", i.type, "status", i.status, "restartable", i.restartable) for i in infos[:n.value]]
    say("  RmGetList", listed())
    if close is not None:
        t = time.monotonic(); marks = []
        r = rm.RmShutdown(h, close, CALLBACK(lambda p: marks.append((round(time.monotonic() - t, 1), p))))
        say(f"  RmShutdown({close}) gave {r} after {time.monotonic() - t:.1f} s", marks[-3:]); say("  RmGetList", listed())
        r = rm.RmRestart(h, 0, None); say("  RmRestart gave", r); time.sleep(4)
    rm.RmEndSession(h)


def answers(pid):
    for x in windows(pid):
        r = ctypes.c_size_t(99); ok = u.SendMessageTimeoutW(x[0], 0x11, 0, 1, 2, 5000, ctypes.byref(r))
        say("    window", x[1:5], "answers WM_QUERYENDSESSION with", r.value if ok else "nothing")


def buttons(pid):
    found = []
    def child(h, _):
        c = ctypes.create_unicode_buffer(128); u.GetClassNameW(h, c, 128); t = ctypes.create_unicode_buffer(256); u.GetWindowTextW(h, t, 256)
        if u.IsWindowVisible(h) and u.IsWindowEnabled(h) and ("Button" in c.value or "Check" in c.value): found.append((h, c.value, t.value.replace("&", "")))
        return True
    for x in windows(pid):
        if x[3]: u.EnumChildWindows(x[0], ENUM(child), 0)
    return found
