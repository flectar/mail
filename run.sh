#!/bin/bash
# In a Fedora container, in /w: the app and drive.py on each compositor, the new way of using the buffers and the old one in turns.
export XDG_RUNTIME_DIR=/tmp/run HOME=/tmp/home LIBGL_ALWAYS_SOFTWARE=1; mkdir -p -m 700 $XDG_RUNTIME_DIR $HOME; mkdir -p /w/out
rpm -q gnome-shell mutter kwin weston sway wlroots mesa-dri-drivers
mkdir -p /run/dbus; dbus-daemon --system --fork # GNOME's shell gives up without one
APP=/w/squashfs-root/AppRun; W=${1:-gnome kwin weston sway}
turns() { for r in 1 2; do for m in new old; do timeout 330 python3 /w/drive.py $APP /w/profile $1 /w/out/$r $m 2>&1; done; done; }
export -f turns; export APP
inside() { # NAME SOCKET, on the compositor's bus
  for i in $(seq 150); do [ -S $XDG_RUNTIME_DIR/$2 ] && break; sleep 0.2; done; sleep 4; export WAYLAND_DISPLAY=$2
  [ $1 = gnome ] && gdbus call --session --dest org.gnome.Shell --object-path /org/gnome/Shell --method org.gnome.Shell.Eval 'Main.overview.hide()'
  turns $1; }
export -f inside
for c in $W; do case $c in
  gnome) dbus-run-session -- bash -c 'gnome-shell --headless --unsafe-mode --no-x11 --virtual-monitor 3840x2160 --wayland-display wl-gnome > /tmp/gnome.log 2>&1 & G=$!; ok=; for i in $(seq 60); do gdbus call --session --dest org.gnome.Shell --object-path /org/gnome/Shell --method org.gnome.Shell.Eval 1 2>/dev/null | grep -q true && { ok=1; break; }; kill -0 $G 2>/dev/null || break; sleep 1; done; if [ -n "$ok" ]; then inside gnome wl-gnome; else kill -9 $G; wait $G; echo "the shell is gone, mutter alone, without pictures"; head -n 60 /tmp/gnome.log; rm -f $XDG_RUNTIME_DIR/wl-gnome*; mutter --headless --virtual-monitor 3840x2160 --wayland-display wl-gnome > /tmp/gnome.log 2>&1 & M=$!; inside gnome wl-gnome; kill $M; fi; kill $G' ;;
  kwin) dbus-run-session -- bash -c 'KWIN_SCREENSHOT_NO_PERMISSION_CHECKS=1 KWIN_COMPOSE=O2 kwin_wayland --virtual --no-lockscreen --width 3840 --height 2160 --socket wl-kwin > /tmp/kwin.log 2>&1 & inside kwin wl-kwin; kill %1' ;;
  weston) printf '[core]\nidle-time=0\n[shell]\npanel-position=none\nbackground-color=0xff334455\n' > /tmp/weston.ini; dbus-run-session -- bash -c 'weston --debug --config=/tmp/weston.ini --backend=headless --renderer=gl --width=3840 --height=2160 --socket=wl-weston > /tmp/weston.log 2>&1 & inside weston wl-weston; kill %1' ;;
  sway) printf 'output HEADLESS-1 resolution 3840x2160\nxwayland disable\nfor_window [app_id=".*"] floating enable\n' > /tmp/sway.conf; dbus-run-session -- bash -c 'env WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman sway -d -c /tmp/sway.conf > /tmp/sway.log 2>&1 & inside sway-pixman wayland-1; kill %1' ;;
esac; grep -q "NOT FINISHED\|NO PICT" /w/out/* 2>/dev/null; tail -n 12 /tmp/$c.log; done; chmod -R a+rwX /w/out
