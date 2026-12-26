import json,select,shutil,sqlite3,sys,time,ctypes,subprocess,datetime
from email.message import EmailMessage
from pathlib import Path
import demo_mailbox as demo, demo_server, windows as system
out,tag=Path(sys.argv[1]).resolve(),sys.argv[2]; apps=[(p.partition("=")[0],Path(p.partition("=")[2]).resolve()) for p in sys.argv[3:]]; V="none"; out.mkdir(parents=True,exist_ok=True)
began=time.monotonic()
def say(*w): print(f"{time.monotonic()-began:6.1f}",*w,flush=True)
def until(what,seconds,name):
    end=time.monotonic()+seconds
    while time.monotonic()<end:
        try:
            if what(): return say(name)
        except sqlite3.Error: pass
        time.sleep(.4)
    snap("failed"); sys.exit("never happened: "+name)
def snap(name): system.screen().save(out/f"{tag}-{V}-{name}.png",optimize=True); say("picture",name)
def idle(self,rest,by_uid):
    self.say("+ idling"); had=len(self.folder)
    while not select.select([self.connection],[],[],.5)[0]:
        if len(self.folder)!=had: had=len(self.folder); self.say(f"* {had} EXISTS")
    self.rfile.readline()
demo_server.Session.do_idle=idle
MIX="🧿🔴 😀 ❤️ 👍🏽 👩‍💻 🇪🇸 1️⃣"
FORMS="❤ ❤️ ❤︎ | ☎ ☎️ ☎︎ | ☀ ☀️ | ⌚ ⌚︎ | ☺ ☺️ | © ©️ | 12 #"
def utf7(s):
    import base64,re
    return re.sub(r"[^\x20-\x7e]+",lambda m:"&"+base64.b64encode(m[0].encode("utf-16-be")).decode().rstrip("=").replace("/",",")+"-",s)
class Box(demo.Mailbox):
    def fill(self):
        a,b=demo.ACCOUNTS.values()
        for name in ("📌 Pinned","🔴 Urgent 🧿"): self.folders[a][utf7(name)]=[]
        def put(sender,subject,text,time_,folder="INBOX",*flags):
            m=EmailMessage(); m["From"]=sender; m["To"]=a; m["Subject"]=subject; m.set_content(text+"\n")
            m.add_alternative(f'<p style="font:16px Segoe UI">{text}</p>',subtype="html"); self.put(a,folder,m,demo.when(time_),*flags)
        put('Helius 🧿 <helius@example.com>',"Colored emoji 🧿🔴","In the message: "+MIX+" and "+FORMS,"9:41 AM")
        put('Ana <ana@example.com>',"All kinds: "+MIX,"First line "+MIX,"9:10 AM")
        put('Bo <bo@example.com>',"Text and emoji: "+FORMS,"First line "+FORMS,"8:30 AM","INBOX","\\Seen")
        put('Cy <cy@example.com>',"No emoji here","Only words","8:00 AM","INBOX","\\Seen")
        for name in list(self.folders[a])[-2:]: put('Cy <cy@example.com>',"In a folder","Words","7:00 AM",name)
def key(vk):
    for up in (0,2): system.user32.keybd_event(vk,0,up,0); time.sleep(.05)
ARM=tag=="windows-11"
system.user32.keybd_event.argtypes=[ctypes.c_ubyte,ctypes.c_ubyte,ctypes.c_uint,ctypes.c_size_t]
if not ARM:
    system.large_screen=lambda:None; system.SCREEN,system.SCALE=system.size(),100
    system.WINDOW=(system.SCREEN[0]-20,system.SCREEN[1]-60)
class COUNTERS(ctypes.Structure):
    _fields_=[("cb",ctypes.c_ulong),("faults",ctypes.c_ulong)]+[(n,ctypes.c_size_t) for n in ("peakws","ws","a","b","c","d","pagefile","peakpagefile","private")]
def memory():
    c=COUNTERS(); c.cb=ctypes.sizeof(c)
    ok=ctypes.WinDLL("psapi").GetProcessMemoryInfo(ctypes.c_void_p(int(system.State.running._handle)),ctypes.byref(c),c.cb)
    return f"private {c.private/1e6:.1f} MB, working set {c.ws/1e6:.1f} MB" if ok else "unknown"
def chord(*vks):
    for vk in vks: system.user32.keybd_event(vk,0,0,0)
    for vk in reversed(vks): system.user32.keybd_event(vk,0,2,0)
def front():
    for n in ("wsl.exe","WindowsTerminal.exe","OpenConsole.exe"): system.end(n)
    ok=system.focus(); time.sleep(1); return ok
def starts(n):
    """From the start of the program to its window, in seconds."""
    took=[]
    for _ in range(n):
        a=time.monotonic(); system.start("flectar"); pid=system.State.running.pid
        while not any(p==pid for _,p,_ in system.windows()):
            if time.monotonic()-a>40: break
            time.sleep(.005)
        took.append(round(time.monotonic()-a,3)); time.sleep(3); system.stop()
    return took
from email.utils import format_datetime
def series(name,app):
    global V; V=name; system.State.app=app
    box=Box(".",out/f"{tag}-{V}-server.log"); box.start(); store=system.DATA/"flectar-mail.db"; shutil.rmtree(system.DATA,ignore_errors=True)
    try:
        system.start("flectar"); until(lambda: store.exists() and demo.ask(store,"SELECT 1 FROM labels"),60,"a store"); time.sleep(8); say(V,"without mail:",memory()); system.stop()
        demo.add_accounts(store); con=sqlite3.connect(store)
        con.execute("INSERT OR REPLACE INTO app_settings VALUES ('settings', ?)",(json.dumps({"theme":"system","undoSendSeconds":10}),))
        con.execute("INSERT INTO labels (name,color,keyword,position,scope,origin) VALUES ('🧿 Eye','#e0708a','eye',3,'global','user')"); con.commit(); con.close()
        for n in (1,2): system.password(n,demo.PASSWORD)
        (system.DATA/"windows.json").write_text(json.dumps({"main":system.window()}))
        system.start("flectar"); until(lambda: demo.fetched(store,box.count),90,"mail"); time.sleep(4); system.stop()
        one=demo.ask(store,"SELECT thread_id FROM messages WHERE subject LIKE 'Colored%'")[0][0]
        (system.DATA/"tabs.json").write_text(json.dumps({"active":0,"tabs":[{"location":{"workspace":"mail","scope":"Unified Inbox","conversation":one},"title":"Colored emoji 🧿🔴"},{"location":{"workspace":"mail","scope":"Unified Inbox"},"title":"Unified Inbox"}]}))
        say(V,"starts:",starts(6))
        system.start("flectar"); time.sleep(12); say("active",front()); time.sleep(3); snap("main"); say(V,"with emoji:",memory())
        # The sidebar's lower part has the account's own folders.
        l,t,rr,b=system.place(); system.user32.SetCursorPos(l+int((rr-l)*.13),t+int((b-t)*.6)); time.sleep(.3)
        system.user32.mouse_event.argtypes=[ctypes.c_ulong,ctypes.c_ulong,ctypes.c_ulong,ctypes.c_ulong,ctypes.c_size_t]
        for _ in range(12): system.user32.mouse_event(0x800,0,0,0xffffffff&-120,0); time.sleep(.05)
        time.sleep(2); snap("folders"); system.pointer()
        say("active",front()); key(0x46); time.sleep(4); snap("forward"); system.stop()
        if ARM and V=="after":
            system.theme("dark"); system.start("flectar"); time.sleep(12); front(); time.sleep(3); snap("dark"); system.stop(); system.theme("light")
        system.start("flectar"); time.sleep(10); front()
        # Mail that arrives while the window is out of the way.
        system.user32.ShowWindow(system.w.HWND(system.State.hwnd),6); time.sleep(2)
        m=EmailMessage(); m["From"]="Helius 🧿 <helius@example.com>"; m["To"]="alex@flectar.com"; m["Subject"]="New mail 🧿🔴"; m.set_content("With emoji 😀\n"); m["Message-ID"]="<n1@example.com>"
        now=datetime.datetime.now().astimezone(); m["Date"]=format_datetime(now)
        inbox=box.server.accounts["alex@flectar.com"]["INBOX"]; inbox.append(demo.Message(len(inbox)+1,m.as_bytes(policy=demo.SMTP),now,[]))
        until(lambda: demo.ask(store,"SELECT 1 FROM messages WHERE subject LIKE 'New mail%'"),60,"new mail"); time.sleep(2); snap("toast"); time.sleep(4)
        chord(0x5B,0x4E if tag=="windows-11" else 0x41); time.sleep(3); snap("center"); key(0x1B)
    finally: system.stop(); box.stop()
say(system.prepare(apps[0][1]))
if ARM: system.theme("light")
failed=[]
for name,app in apps:
    try: series(name,app)
    except (Exception,SystemExit) as e: failed.append(f"{name}: {e!r}"); say(failed[-1])
sys.exit("; ".join(failed) or None)
