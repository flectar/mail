"""A plain X11 desktop for the photographs: a screen of high resolution, a window manager, a keyring."""
import json,os,subprocess,time
from pathlib import Path
from PIL import Image
DATA=Path.home()/".local/share/flectar-mail"
class State: app=running=None
def run(*c,must=True,**k):
    r=subprocess.run([str(x) for x in c],capture_output=True,text=True,timeout=60,**k)
    if must and r.returncode: raise SystemExit(f"{c}: {r.stdout[-300:]}{r.stderr[-500:]}")
    return r.stdout.strip()
def prepare(app):
    run("xsetroot","-solid","#5b7f9e")
    return "Linux "+run("lsb_release","-ds")+"; text: "+run("fc-match","sans-serif")+"; emoji: "+run("fc-match","emoji")
def theme(name): pass
def finish(): pass
def window(): return {"width":1320,"height":800,"position":[120,100]}
def password(number,secret):
    service=json.loads((DATA/"keyring.json").read_text())["service"]
    run("secret-tool","store","--label=mail","service",service,"username",f"{number}:password","target","default",input=secret)
def start(look):
    State.running=subprocess.Popen([str(State.app)],env={**os.environ,"FLECTAR_LOOK":look})
def stop():
    if State.running:
        State.running.terminate()
        try: State.running.wait(15)
        except subprocess.TimeoutExpired: State.running.kill(); State.running.wait()
        State.running=None; time.sleep(1)
def windows(): return run("xdotool","search","--onlyvisible","--name","Flectar|emoji|Inbox",must=False).split()
def focus():
    found=windows(); print("windows",found,flush=True)
    if not found: return False
    run("xdotool","windowactivate","--sync",found[-1],must=False); run("xdotool","mousemove","2860","960"); return True
def key(k): run("xdotool","key",k,must=False)
def memory():
    rows=dict(l.split(":",1) for l in Path(f"/proc/{State.running.pid}/smaps_rollup").read_text().splitlines()[1:])
    n=lambda k:int(rows[k].split()[0])/1000
    return f"private {n('Private_Clean')+n('Private_Dirty'):.1f} MB, proportional {n('Pss'):.1f} MB"
def screen():
    run("import","-window","root","/tmp/screen.png"); p=Image.open("/tmp/screen.png").convert("RGB"); p.load(); return p
