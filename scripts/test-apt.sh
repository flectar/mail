#!/usr/bin/env bash
# Run only in a disposable container of a supported Debian or Ubuntu release:
# installs packages and a test user.
# Installs Flectar Mail from the signed repository scripts/build-apt-repo.sh
# builds, through its published .sources file pointed at the local copy, and
# updates an older package from it.
# Usage: bash scripts/test-apt.sh /absolute/path/apt-repo /results
set -euo pipefail

# shellcheck disable=SC1091
. /etc/os-release
printf 'Testing on %s\n' "${PRETTY_NAME:-$ID}"
export DEBIAN_FRONTEND=noninteractive
# Recommended packages stay off so they cannot hide missing requirements.
install_packages() {
  apt-get install -y --no-install-recommends "$@"
}

project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
repo="$(realpath "${1:?Repository directory is required}")"
results="$(realpath "${2:?Results directory is required}")"
if dpkg-query --show flectar-mail 2>/dev/null; then
  printf 'Expected a clean container without Flectar Mail installed.\n' >&2
  exit 1
fi
index="$repo/dists/stable/main/binary-$(dpkg --print-architecture)/Packages"
package="$repo/$(sed -n 's/^Filename: //p' "$index")"
test -f "$package"
version="$(dpkg-deb --field "$package" Version)"
dpkg-deb --field "$package" Depends | tee "$results/depends.txt"

# The published .sources file and list of mirrors, served from the local copy
# instead. Its own key is the only one that signed the metadata, so apt refuses
# the repository, and this update fails, unless the two agree.
sed "s|^[^\t]*|file:$repo/|" "$repo/mirrors.txt" >"$results/mirrors.txt"
install -m0644 "$results/mirrors.txt" /etc/apt/flectar-mail-mirrors.txt
sed "s|^URIs: .*|URIs: mirror+file:/etc/apt/flectar-mail-mirrors.txt|" \
  "$repo/flectar-mail.sources" >"$results/flectar-mail.sources"
install -m0644 "$results/flectar-mail.sources" /etc/apt/sources.list.d/flectar-mail.sources
apt-get -o Acquire::Retries=3 update
apt-cache policy flectar-mail | tee "$results/policy.txt"
# Resolve dependencies before adding any test tools, which must not hide
# missing runtime requirements.
install_packages flectar-mail
test "$(dpkg-query --show --showformat='${Version}' flectar-mail)" = "$version"
test -x /usr/bin/flectar-mail
test -f /usr/lib/flectar-mail/libpdfium.so
dpkg-query --show | sort >"$results/installed-packages.txt"

# Exercise dynamically loaded libraries and the installed PDF worker before
# desktop test dependencies can supply libraries missing from our Depends.
install_packages python3
python3 - <<'PY'
import ctypes

for library in (
    "libfontconfig.so.1", "libX11.so.6", "libX11-xcb.so.1",
    "libXcursor.so.1", "libXi.so.6", "libwayland-client.so.0",
    "libxkbcommon.so.0", "libxkbcommon-x11.so.0",
):
    ctypes.CDLL(library)
    print(f"Loaded runtime library: {library}")
PY
useradd --create-home flectar-apt-test
chown flectar-apt-test:flectar-apt-test "$results"
runuser -u flectar-apt-test -- python3 "$project_dir/scripts/test-pdf-preview.py" \
  /usr/bin/flectar-mail "$results/pdf-preview.png"

# Require an actual rendered frame and a successful exit. The RPM's test also
# starts the app on Wayland; this one checks the package, on X11 alone.
install_packages dbus xauth xvfb
runuser -u flectar-apt-test -- dbus-run-session -- xvfb-run -a -s '-screen 0 1280x1024x24' \
  python3 "$project_dir/scripts/benchmark-startup.py" \
  --binary /usr/bin/flectar-mail --rounds 1 --settle-seconds 0 --idle-seconds 1 \
  --output "$results/x11.json"

remove_package() {
  apt-get remove -y flectar-mail
  test ! -e /usr/bin/flectar-mail
  test ! -e /usr/lib/flectar-mail
  test ! -e /usr/share/applications/com.flectar.mail.desktop
  test ! -e /usr/share/metainfo/com.flectar.mail.metainfo.xml
}
remove_package

# Someone who installed an older release's .deb by hand gets this one with the
# system's updates. The older one is this package under a lower version, with
# a file that the update has to take away.
older="$(mktemp -d)"
chmod 755 "$older"
dpkg-deb --raw-extract "$package" "$older/root"
sed -i 's/^Version: .*/Version: 0.0.1/' "$older/root/DEBIAN/control"
touch "$older/root/usr/lib/flectar-mail/older-release"
dpkg-deb -Znone --build "$older/root" "$older/flectar-mail.deb"
install_packages "$older/flectar-mail.deb"
test "$(dpkg-query --show --showformat='${Version}' flectar-mail)" = 0.0.1
test -e /usr/lib/flectar-mail/older-release
apt-get install -y --no-install-recommends --only-upgrade flectar-mail
test "$(dpkg-query --show --showformat='${Version}' flectar-mail)" = "$version"
test ! -e /usr/lib/flectar-mail/older-release
remove_package

rm /etc/apt/sources.list.d/flectar-mail.sources /etc/apt/flectar-mail-mirrors.txt
printf 'APT installation, PDF rendering, X11 startup, update and removal passed.\n'
