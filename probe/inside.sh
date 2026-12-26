#!/bin/bash
# inside.sh SETUP PART: plain (nothing around the shell), mock (a stand-in for the login service) or systemd (the real one)
set -u
export PART=$2; chmod 777 /out
umount /dev/dri 2>/dev/null; rm -rf /dev/dri; mkdir -p /tmp/.X11-unix; chmod 1777 /tmp/.X11-unix
R=/run/user/$(id -u tester)
if [ $1 = systemd ]; then
  runuser -l tester -c "export PART=$PART XDG_RUNTIME_DIR=$R; exec dbus-run-session -- bash /probe/gnome-probe.sh"; exit $?
fi
mkdir -p /run/dbus $R; chown tester $R; chmod 700 $R; dbus-daemon --system --fork
[ $1 = mock ] && { python3 -m dbusmock --system --template logind > /out/logind.log 2>&1 & sleep 2; }
runuser -u tester -- env XDG_RUNTIME_DIR=$R dbus-run-session -- bash /probe/gnome-probe.sh
