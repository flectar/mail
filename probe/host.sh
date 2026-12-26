#!/bin/bash
# host.sh PART...: prepares the image, finds a setup in which GNOME Shell runs, then does the parts at once
set -u
cat > Dockerfile.probe <<'D'
FROM fedora:45
COPY out/beta2.rpm /beta2.rpm
RUN dnf install -y -q gnome-shell xorg-x11-server-Xwayland xeyes dbus-daemon glib2 procps-ng dejavu-sans-fonts mesa-dri-drivers systemd python3-dbusmock gdb util-linux /beta2.rpm && useradd tester
D
printf '*\n!out/beta2.rpm\n' > Dockerfile.probe.dockerignore
docker build -q -t probe -f Dockerfile.probe . || exit 1
one() { # SETUP PART
  local v="--rm --privileged --shm-size 1g -v $PWD/out:/out -v $PWD/new:/new -v $PWD/probe:/probe" r
  if [ $1 = systemd ]; then
    docker run -d --name s-$2 --cgroupns private $v probe /sbin/init > /dev/null; sleep 8
    timeout 600 docker exec s-$2 bash /probe/inside.sh $1 $2; r=$?; docker stop -t 2 s-$2 > /dev/null; return $r
  fi
  timeout 600 docker run $v probe bash /probe/inside.sh $1 $2
}
for setup in mock systemd none; do
  [ $setup = none ] && { echo "no setup works"; exit 1; }
  echo "######## setup $setup"; one $setup check > check.txt 2>&1; r=$?
  grep -v dbus-daemon check.txt; [ $r = 0 ] && break
done
for p in "$@"; do one $setup $p > $p.txt 2>&1 & done; wait
for p in "$@"; do echo "######## $p"; grep -vE "dbus-daemon|xdg-desktop-portal|goa-daemon|GNOME Shell-Message|MESA|^\*\* Message" $p.txt; done
