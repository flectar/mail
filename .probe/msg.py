"""msg.py results tag name=app ...: opens messages with emoji in the app, photographs them, and
notes what each paint took. An app whose name starts with glifo runs with the adapter off."""
import json,os,re,select,shutil,sqlite3,subprocess,sys,time
from email.message import EmailMessage
from pathlib import Path
import demo_mailbox as demo, demo_server
MAC=sys.platform=="darwin"
if MAC: import mac as system
else: import linux as system
out,tag=Path(sys.argv[1]).resolve(),sys.argv[2]; apps=[(p.partition("=")[0],Path(p.partition("=")[2]).resolve()) for p in sys.argv[3:]]; V="none"; out.mkdir(parents=True,exist_ok=True)
LOG=Path("/tmp/app-said.txt"); began=time.monotonic()
def say(*w): print(f"{time.monotonic()-began:6.1f}",*w,flush=True)
def snap(name): system.screen().save(out/f"{tag}-{V}-{name}.png",optimize=True)
def until(what,seconds,name):
    end=time.monotonic()+seconds
    while time.monotonic()<end:
        try:
            if what(): return say(name)
        except sqlite3.Error: pass
        time.sleep(.4)
    snap("failed"); sys.exit("never happened: "+name)
def idle(self,rest,by_uid):
    self.say("+ idling"); select.select([self.connection],[],[]); self.rfile.readline()
demo_server.Session.do_idle=idle
MIX="🧿🔴 😀 ❤️ 👍🏽 👩‍💻 🇪🇸 1️⃣ 🏃 🏃‍➡️ 🚶 🚶‍➡️"
ALL=[chr(c) for a,b in ((0x1f600,0x1f64f),(0x1f400,0x1f43e),(0x1f442,0x1f4fc),(0x1f680,0x1f6c5),(0x1f910,0x1f93a),(0x1f947,0x1f9ff)) for c in range(a,b+1)][:500]
P='<div style="font:16px sans-serif;margin:12px">%s</div>'
LOOK=P%(f'<h1>Heading 😀 🧿 🎉</h1><p>In the text: {MIX}</p><p style="background:#123a5e;color:#fff;padding:8px">On a color: {MIX}</p>'
 f'<p><i>Italics 😀 🎉</i> <b>Bold 😀 🎉</b> <s>Struck 😀</s> <span style="opacity:.4">Faint 😀 🎉</span> <a href="https://example.com">Link 😀</a> <small>Small 😀 🎉</small></p>'
 '<div style="font-size:64px;line-height:80px">😀🧿🎉🇪🇸</div>'
 '<div style="height:90px"><span style="display:inline-block;transform:rotate(30deg);margin:20px 60px;font-size:28px">Turned 😀</span><span style="display:inline-block;transform:scale(2);margin:20px 90px">Scaled 😀</span></div>'
 '<div style="font-size:180px;line-height:200px">😀🎉</div>')
MAILS={"look":LOOK,"many":P%(" ".join(ALL)),"same":P%(" ".join(ALL[i%20*7] for i in range(2000))),"plain":"\n".join("Emoji "+" ".join(ALL[i:i+10]) for i in range(0,500,10)),"none":P%("Only words in this message, for comparison. "*120)}
class Box(demo.Mailbox):
    def fill(self):
        a,_=demo.ACCOUNTS.values()
        for n,(name,html) in enumerate(MAILS.items()):
            m=EmailMessage(); m["From"]="Ana <ana@example.com>"; m["To"]=a; m["Subject"]=f"Emoji {name}"; m.set_content((html if name=="plain" else "Emoji")+"\n")
            if name!="plain": m.add_alternative(html,subtype="html")
            self.put(a,"INBOX",m,demo.when(f"9:{40-n} AM"))
def memory():
    if not MAC: return system.memory()
    return " ".join(re.findall(r"Footprint: \S+ \S+",system.run("footprint",system.pid(),must=False))[:1])
def start(name):
    env={"FLECTAR_RENDER_TIMINGS":"1","FLECTAR_LOOK":"flectar"}
    if name.startswith("glifo"): env["FLECTAR_PROBE_GLIFO"]="1"
    LOG.write_text("")
    if MAC:
        system.pointer(); system.State.look,system.State.number="flectar",None
        system.run("open","--stderr",LOG,*(x for k,v in env.items() for x in ("--env",f"{k}={v}")),system.State.app); time.sleep(2)
    else: system.State.running=subprocess.Popen([str(system.State.app)],env={**os.environ,**env},stderr=LOG.open("w"))
def hand(*w):
    if MAC: return system.run("/tmp/hand",w[0],996,560,*w[1:])
    system.run("xdotool","mousemove","1920","1100")
    if w[0]=="click": system.run("xdotool","click","1")
    else: system.run("xdotool","click","--repeat",w[1],"--delay","100","5")
def zoom():
    if MAC: system.run("osascript","-e",'tell application "System Events" to key code 24 using command down',must=False)
    else: system.key("ctrl+equal")
class Paints:
    at=0
    def news(self,what):
        said=LOG.read_text(errors="replace"); new=said[self.at:]; self.at=len(said)
        t=[sum(map(float,m)) for m in re.findall(r"email tiles .*?scene\+encode=([\d.]+)ms raster\+cache=([\d.]+)ms copy=([\d.]+)ms",new)]
        return f"{what}: {len(t)} paints, {sum(t):.1f} ms, longest {max(t,default=0):.1f} ms, middle {sorted(t)[len(t)//2] if t else 0:.1f} ms"
def open_mail(name,store,mail,theme="light"):
    one=demo.ask(store,"SELECT thread_id FROM messages WHERE subject=?",f"Emoji {mail}")[0][0]
    con=sqlite3.connect(store); con.execute("INSERT OR REPLACE INTO app_settings VALUES ('settings', ?)",(json.dumps({"theme":theme,"undoSendSeconds":10}),)); con.commit(); con.close()
    (system.DATA/"tabs.json").write_text(json.dumps({"active":0,"tabs":[{"location":{"workspace":"mail","scope":"Unified Inbox","conversation":one},"title":f"Emoji {mail}"},{"location":{"workspace":"mail","scope":"Unified Inbox"},"title":"Unified Inbox"}]}))
    p=Paints(); start(name); time.sleep(9); system.focus(); time.sleep(2); label=mail if theme=="light" else mail+"-"+theme; snap(label)
    row=[p.news("first"),"memory "+str(memory())]
    if theme=="light":
        hand("click"); time.sleep(1); p.news(""); hand("scroll","40"); time.sleep(2); row.append(p.news("scrolling")); snap(label+"-scrolled")
        for _ in 1,2: zoom(); time.sleep(1.5)
        row.append(p.news("zoom")); snap(label+"-zoomed"); row.append("memory "+str(memory()))
    say(V,label,"|"," | ".join(row)); shutil.copy(LOG,out/f"{tag}-{V}-{label}-said.txt"); system.stop()
def series(name,app):
    global V; V=name; system.State.app=app
    if MAC:
        s=subprocess.run(["codesign","-dvvv",str(app)],capture_output=True,text=True).stderr
        team=re.search(r"TeamIdentifier=(\S+)$",s,re.M); system.State.reader=f"teamid:{team[1]}" if team else "cdhash:"+re.search(r"CDHash=(\S+)",s)[1].lower()
    box=Box(".",out/f"{tag}-{V}-server.log"); box.start(); store=system.DATA/"flectar-mail.db"; shutil.rmtree(system.DATA,ignore_errors=True)
    try:
        start(name); until(lambda: store.exists() and demo.ask(store,"SELECT 1 FROM labels"),60,"a store"); time.sleep(6); say(V,"without mail:",memory()); system.stop()
        demo.add_accounts(store)
        for n in (1,2): system.password(n,demo.PASSWORD)
        (system.DATA/"windows.json").write_text(json.dumps({"main":system.window()}))
        start(name); until(lambda: demo.fetched(store,box.count),90,"mail"); time.sleep(3); system.stop()
        for mail in MAILS: open_mail(name,store,mail)
        open_mail(name,store,"look","dark")
    finally: system.stop(); box.stop()
failed=[]
try:
    say(system.prepare(apps[0][1])); system.theme("light")
    if MAC: system.run("clang","-framework","ApplicationServices","-o","/tmp/hand",Path(__file__).with_name("hand.c"))
    for name,app in apps:
        try: series(name,app)
        except (Exception,SystemExit) as e: failed.append(f"{name}: {e!r}"); say(failed[-1])
finally: system.finish()
sys.exit("; ".join(failed) or None)
