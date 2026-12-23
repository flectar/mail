#!/usr/bin/env bash
# Tests the Flatpak's credentials against a real Secret portal, with GNOME
# Keyring as its backend. Run it inside dbus-run-session after installing
# com.flectar.mail.yml, as the flatpak-secrets job in quality.yml does.
set -euo pipefail
mkdir -p ~/.config/xdg-desktop-portal
printf '[preferred]\ndefault=gtk;\norg.freedesktop.impl.portal.Secret=gnome-keyring;\n' > ~/.config/xdg-desktop-portal/portals.conf
export XDG_CURRENT_DESKTOP=GNOME
# A new login, whose password opens the login keyring.
log_in() { printf 'e2e-keyring-password' | gnome-keyring-daemon --replace --unlock --components=secrets --daemonize; }
log_in
test -f /usr/share/xdg-desktop-portal/portals/gnome-keyring.portal
# The program's answer is all of stdout. On stderr, Flatpak's D-Bus proxy can
# still warn after it, when the program quits before the bus's last reply.
app() { flatpak run "$@"; }
expect() {
  local want=$1 got
  shift
  got=$(app "$@")
  echo "$* -> $got"
  # shellcheck disable=SC2053 # $want is a pattern.
  if [[ "$got" != $want ]]; then
    echo "FAIL: expected $want" >&2
    exit 1
  fi
}

# An earlier bundle with keyring access stored a credential there.
expect "OK seeded" --talk-name=org.freedesktop.secrets com.flectar.mail seed-keyring
expect "OK old-keyring-secret" --talk-name=org.freedesktop.secrets com.flectar.mail keyring-load
# Flathub's build: no keyring access, so this works only through the Secret portal.
expect "OK stored" com.flectar.mail store
expect "OK e2e-portal-secret" com.flectar.mail load
sealed=$(find ~/.var/app/com.flectar.mail -name credentials.sealed)
echo "sealed file: $sealed"
test -s "$sealed"
if grep -a -q -e e2e-portal-secret -e 1:password "$sealed"; then echo "FAIL: plaintext in the sealed file" >&2; exit 1; fi
head -c 8 "$sealed"; echo
# Without keyring access the old credential is out of reach, and nothing breaks.
expect "ERR auth failed: no stored credential" com.flectar.mail load-moved
# The bundle with keyring access moves it into the sealed file and off the keyring.
expect "OK old-keyring-secret" --talk-name=org.freedesktop.secrets com.flectar.mail load-moved
expect "OK old-keyring-secret" com.flectar.mail load-moved
keyring_after=$(app --talk-name=org.freedesktop.secrets com.flectar.mail keyring-load)
echo "keyring after the move -> $keyring_after"
[[ "$keyring_after" == ERR* ]] || { echo "FAIL: the keyring still holds the moved credential" >&2; exit 1; }

# GNOME Keyring's portal refuses in a login that started without a default
# keyring, even once the user has made one. A default keyring that doesn't
# exist does the same without a prompt for the new one's password.
rm -rf ~/.var/app/com.flectar.mail
printf missing > ~/.local/share/keyrings/default
log_in
expect "ERR *The Secret portal gave no secret (it refused the request), so Flectar Mail needs access to the keyring: *" com.flectar.mail store
busctl --user call org.freedesktop.secrets /org/freedesktop/secrets org.freedesktop.Secret.Service \
  SetAlias so default /org/freedesktop/secrets/collection/login
expect "OK stored" --talk-name=org.freedesktop.secrets com.flectar.mail store
expect "OK e2e-portal-secret" --talk-name=org.freedesktop.secrets com.flectar.mail load
sealed=$(find ~/.var/app/com.flectar.mail -name credentials.sealed)
[[ -z "$sealed" ]] || { echo "FAIL: sealed without the portal's secret" >&2; exit 1; }
# From the next login the portal works, and the credential moves into the file.
log_in
expect "OK e2e-portal-secret" --talk-name=org.freedesktop.secrets com.flectar.mail load
expect "OK e2e-portal-secret" com.flectar.mail load
echo "PASS secret portal end to end"
