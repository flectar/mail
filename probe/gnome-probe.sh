#!/bin/bash
# Runs as a user inside the container. How long a start stays open in GNOME Shell.
set -u
export HOME=/home/tester LANG=C.UTF-8 XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=GNOME
unset DISPLAY WAYLAND_DISPLAY
mkdir -p $XDG_RUNTIME_DIR ~/.local/share/applications ~/bin; chmod 700 $XDG_RUNTIME_DIR
D=~/.local/share/applications/com.flectar.mail.desktop
sed "s#^Exec=flectar-mail %U#Exec=$HOME/bin/app %U#" /usr/share/applications/com.flectar.mail.desktop > $D; grep -E "^(Name|Exec|StartupNotify)=" $D
use() { ln -sfn "$1" ~/bin/app; echo "== program: $1"; }
use /usr/bin/flectar-mail
gsettings set org.gnome.shell welcome-dialog-last-shown-version 9999
gnome-shell --version
gnome-shell --headless --unsafe-mode --virtual-monitor 1280x800 > /out/shell-${PART:-beta}.log 2>&1 &
js() { gdbus call --session --timeout 10 --dest org.gnome.Shell --object-path /org/gnome/Shell --method org.gnome.Shell.Eval "$1"; }
up=; for i in $(seq 1 60); do js 1 2>/dev/null | grep -q true && { up=1; break; }; kill -0 $! 2>/dev/null || break; sleep 0.5; done
if [ -z "$up" ]; then
  echo "!!!!! GNOME Shell did not come up"; js 1; tail -40 /out/shell-${PART:-beta}.log
  pkill gnome-shell; sleep 1; timeout 60 gdb -batch -ex "set debuginfod enabled off" -ex run -ex "bt 30" --args gnome-shell --headless --unsafe-mode --virtual-monitor 1280x800 2>&1 | grep -v "New Thread\|exited\]" | tail -50
  exit 42
fi
echo "+++++ GNOME Shell is up"; [ "${PART:-}" = check ] && { sleep 5; js "String(Main.layoutManager._startingUp)"; js 1 | grep -q true; exit $?; }
js "globalThis.F={log:[],last:'',t0:Date.now()}; F.gi=imports.gi; F.app=()=>F.gi.Shell.AppSystem.get_default().lookup_app('com.flectar.mail.desktop');
F.get=(n,f)=>{try{return n+'='+f()}catch(e){return n+'=ERR '+e}};
F.look=()=>{let x=[F.get('state',()=>['STOPPED','STARTING','RUNNING'][F.app().state]),F.get('windows',()=>F.app().get_n_windows()),F.get('focus',()=>global.display.focus_window?global.display.focus_window.get_wm_class():'none'),F.get('starts',()=>JSON.stringify(F.seqs.filter(q=>!q.get_completed()).map(q=>q.get_id()))),F.get('all',()=>JSON.stringify(global.get_window_actors().map(a=>a.meta_window.get_wm_class()+(a.meta_window.skip_taskbar?' skips-taskbar':'')+(a.meta_window.minimized?' minimized':'')+' type'+a.meta_window.get_window_type())))].join(' '); if(x!==F.last){F.last=x;F.log.push(((Date.now()-F.t0)/1000).toFixed(1)+'s '+x)} return true;};
F.seqs=[]; F.gi.Shell.WindowTracker.get_default().connect('startup-sequence-changed',(t,q)=>{if(!F.seqs.includes(q)){F.seqs.push(q);q.connect('timeout',()=>F.log.push(((Date.now()-F.t0)/1000).toFixed(1)+'s ran out: '+q.get_id()))} F.look()});
F.gi.GLib.timeout_add(F.gi.GLib.PRIORITY_DEFAULT,50,()=>{F.look();return true}); F.look(); F.log.join(' / ')"
js "imports.gi.GLib.getenv('DISPLAY')+' '+imports.gi.GLib.getenv('WAYLAND_DISPLAY')+' '+imports.gi.GLib.getenv('XAUTHORITY')" | tee /tmp/env
go() { js "F.t0=Date.now();F.log=[];F.last='';F.app().activate_full(-1,Math.floor(F.gi.GLib.get_monotonic_time()/1000));0"; }
said() { js "F.log.join('\\\\n')" | sed 's/\\\\n/\n/g;s/\\n/\n/g'; }
start() { echo "-- $1"; go; local e=$((SECONDS + ${2:-19})); while [ $SECONDS -lt $e ]; do js "F.look()" > /dev/null; sleep 0.2; done; said; }
hide() { js "global.get_window_actors().map(a=>a.meta_window).filter(w=>w.get_wm_class()==='com.flectar.mail').forEach(w=>w.delete(global.get_current_time()));0" >/dev/null; sleep 4; echo "after closing: windows $(js "global.get_window_actors().filter(a=>a.meta_window.get_wm_class()==='com.flectar.mail').length"), processes $(pgrep -fc 'flectar-mail|bin/app')"; }
finish() { pkill -f 'bin/app|flectar-mail'; sleep 3; }
round() { # LABEL PROGRAM
  use "$2"; start "$1, first start"; hide; start "$1, opened again from the background"; hide; start "$1, opened again once more"; finish; }
PART=${PART:-beta}; echo "##### part $PART"
# Closing the window keeps the app running, a setting of its own.
prepare() { start "first start, for the setting" 6; hide; finish; local db=$(find ~ -name flectar-mail.db | head -1); echo "database $db"
  python3 - "$db" <<'P'
import json,sqlite3,sys
c=sqlite3.connect(sys.argv[1]); r=c.execute("SELECT value FROM app_settings WHERE key='settings'").fetchone()
v=json.loads(r[0]) if r else {}; v.setdefault('theme','system'); v.setdefault('undoSendSeconds',10); v.update(keepRunningOnClose=True,showTrayIcon=False,startInBackground=False)
c.execute("INSERT INTO app_settings (key,value) VALUES ('settings',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[json.dumps(v)]); c.commit(); print('setting', c.execute("SELECT value FROM app_settings WHERE key='settings'").fetchone()[0][:300])
P
}
prepare
if [ $PART = nox ]; then
  echo "##### no Xwayland running"; js "global.display.get_x11_display?String(global.display.get_x11_display()):'?'"
  round "beta 2 without Xwayland" /usr/bin/flectar-mail
  grep -v FLECTAR_ /out/shell-$PART.log | tail -15; exit 0
fi
set -- $(tr -d "(),'\"" < /tmp/env); X=${2:-}; A=${4:-}
DISPLAY=$X XAUTHORITY=$A xeyes & sleep 3
echo "##### Xwayland running: $(pgrep -a Xwayland | cut -c1-80)"
case $PART in
beta) round "beta 2" /usr/bin/flectar-mail ;;
new) round "new" /new/flectar-mail ;;
mixed)
  use /usr/bin/flectar-mail; start "beta 2 is running" 8; hide; use /new/flectar-mail; start "beta 2 is running, the new one is started"; finish
  use /new/flectar-mail; start "the new one is running" 8; hide; use /usr/bin/flectar-mail; start "the new one is running, beta 2 is started"; finish ;;
x11)
  sed -i "s#^Exec=#Exec=env WAYLAND_DISPLAY= #" $D; sleep 3
  round "new as an X11 window" /new/flectar-mail ;;
x11beta)
  sed -i "s#^Exec=#Exec=env WAYLAND_DISPLAY= #" $D; sleep 3
  round "beta 2 as an X11 window" /usr/bin/flectar-mail ;;
esac
js "F.gi.Shell.Screenshot?1:0" ; grep -v FLECTAR_ /out/shell-$PART.log | tail -15
