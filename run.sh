#!/bin/bash
# In a Fedora container: release.py on each compositor, headless.
export XDG_RUNTIME_DIR=/tmp/run HOME=/tmp/home LIBGL_ALWAYS_SOFTWARE=1; mkdir -p -m 700 $XDG_RUNTIME_DIR $HOME
rpm -q mutter kwin weston sway wlroots mesa-dri-drivers; ls -l /dev/dri 2>&1
one() { # NAME SOCKET COMMAND...
  local name=$1 sock=$2; shift 2; "$@" > /tmp/$name.log 2>&1 & local p=$!
  for i in $(seq 100); do [ -S $XDG_RUNTIME_DIR/$sock ] && break; sleep 0.2; done; sleep 2
  { echo "=== $name"; grep -i -m4 "GL renderer\|OpenGL renderer\|compositing type\|Creating .* renderer\|llvmpipe\|QPainter" /tmp/$name.log
    WAYLAND_DISPLAY=$sock timeout 40 python3 /w/release.py 1320 800; WAYLAND_DISPLAY=$sock timeout 40 python3 /w/release.py 3840 2160
    [ $? = 0 ] || tail -n 25 /tmp/$name.log; } > /tmp/$name.out 2>&1
  kill $p; cat /tmp/$name.out; }
one mutter wl-mutter dbus-run-session -- mutter --headless --wayland --no-x11 --virtual-monitor 3840x2160 --wayland-display wl-mutter
one kwin-gl wl-kwin dbus-run-session -- env KWIN_COMPOSE=O2 QT_LOGGING_RULES="kwin_*.debug=true" kwin_wayland --virtual --no-lockscreen --width 3840 --height 2160 --socket wl-kwin
one kwin-painter wl-kwinq dbus-run-session -- env KWIN_COMPOSE=Q kwin_wayland --virtual --no-lockscreen --width 3840 --height 2160 --socket wl-kwinq
one weston-gl wl-wgl weston --backend=headless --renderer=gl --width=3840 --height=2160 --socket=wl-wgl --idle-time=0
printf 'output HEADLESS-1 resolution 3840x2160\nxwayland disable\n' > /tmp/sway.conf
one sway-gl wayland-1 env WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=gles2 WLR_RENDERER_ALLOW_SOFTWARE=1 sway -d -c /tmp/sway.conf
exit 0
