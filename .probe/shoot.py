import json,select,shutil,sqlite3,sys,time,subprocess
from email.message import EmailMessage
from pathlib import Path
import demo_mailbox as demo, demo_server, linux as system
out,tag=Path(sys.argv[1]).resolve(),sys.argv[2]; apps=[(p.partition("=")[0],Path(p.partition("=")[2]).resolve()) for p in sys.argv[3:]]; V="none"; out.mkdir(parents=True,exist_ok=True)
began=time.monotonic()
def say(*w): print(f"{time.monotonic()-began:6.1f}",*w,flush=True)
def snap(name): system.screen().save(out/f"{tag}-{V}-{name}.png",optimize=True); say("picture",name)
def until(what,seconds,name):
    end=time.monotonic()+seconds
    while time.monotonic()<end:
        try:
            if what(): return say(name)
        except sqlite3.Error: pass
        time.sleep(.4)
    snap("failed"); sys.exit("never happened: "+name)
def idle(self,rest,by_uid):
    self.say("+ idling")
    select.select([self.connection],[],[])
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
def memory(): return system.memory()
def series(name,app):
    global V; V=name; system.State.app=app
    box=Box(".",out/f"{tag}-{V}-server.log"); box.start(); store=system.DATA/"flectar-mail.db"; shutil.rmtree(system.DATA,ignore_errors=True)
    try:
        system.start("flectar"); until(lambda: store.exists() and demo.ask(store,"SELECT 1 FROM labels"),60,"a store"); time.sleep(6); say(V,"without mail:",memory()); system.stop()
        demo.add_accounts(store); con=sqlite3.connect(store)
        con.execute("INSERT OR REPLACE INTO app_settings VALUES ('settings', ?)",(json.dumps({"theme":"system","undoSendSeconds":10}),)); con.commit(); con.close()
        for n in (1,2): system.password(n,demo.PASSWORD)
        (system.DATA/"windows.json").write_text(json.dumps({"main":system.window()}))
        system.start("flectar"); until(lambda: demo.fetched(store,box.count),90,"mail"); time.sleep(4); system.stop()
        one=demo.ask(store,"SELECT thread_id FROM messages WHERE subject LIKE 'Colored%'")[0][0]
        (system.DATA/"tabs.json").write_text(json.dumps({"active":0,"tabs":[{"location":{"workspace":"mail","scope":"Unified Inbox","conversation":one},"title":"Colored emoji 🧿🔴"},{"location":{"workspace":"mail","scope":"Unified Inbox"},"title":"Unified Inbox"}]}))
        system.start("flectar"); time.sleep(12); say("active",system.focus()); time.sleep(3); snap("main"); say(V,"with emoji:",memory())
        system.key("f"); time.sleep(4); snap("forward")
    finally: system.stop(); box.stop()
failed=[]
try:
    say(system.prepare(apps[0][1])); system.theme("light")
    for name,app in apps:
        try: series(name,app)
        except (Exception,SystemExit) as e: failed.append(f"{name}: {e!r}"); say(failed[-1])
finally: system.finish()
sys.exit("; ".join(failed) or None)
