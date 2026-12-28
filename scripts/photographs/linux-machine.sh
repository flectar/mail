#!/usr/bin/env bash
# Makes a new container the computer of somebody who has just installed GNOME, KDE
# Plasma or Omarchy, and takes the photographs there. The Photographs workflow runs
# it as root, in Fedora's image for the first two and in Arch Linux's for Omarchy:
#
#   linux-machine.sh gnome|kde|omarchy PACKAGE PICTURES
#
# PACKAGE is the released .rpm, for Omarchy the folder an AppImage unpacks to. For
# Omarchy, OMARCHY_PATH is a copy of its repository at its newest release.
set -euo pipefail

if [[ "${GITHUB_ACTIONS:-}" != true || "${RUNNER_ENVIRONMENT:-}" != github-hosted ]]; then
  echo "This changes the packages, the users and the settings of the computer. It runs only on GitHub's machines (.github/workflows/photographs.yml)." >&2
  exit 1
fi

system=$1 package=$(realpath "$2") pictures=$3
here=$(dirname "$(realpath "$0")")

fedora() {
  dnf install -y -q "$@" glibc-langpack-en gnome-keyring libsecret python3-dbus python3-dbusmock procps-ng dbus-daemon glib2 \
    mesa-dri-drivers sudo python3-pillow "$package" > /tmp/packages.log 2>&1 || { tail -40 /tmp/packages.log; exit 1; }
  app=$(readlink -f "$(command -v flectar-mail)")
}

omarchy() {
  # Omarchy's own source of packages, as on a new installation. The image's settings
  # leave languages out, and go with that.
  cp "$OMARCHY_PATH/default/pacman/pacman-stable.conf" /etc/pacman.conf
  cp "$OMARCHY_PATH/default/pacman/mirrorlist-stable" /etc/pacman.d/mirrorlist
  sed -i 's/^\[options\]/&\nDisableSandbox/' /etc/pacman.conf
  pacman-key --init 2> /dev/null
  pacman-key --populate archlinux > /dev/null 2>&1
  local key
  key=$(grep -oP '^omarchy_key=\K[0-9A-F]{40}$' "$OMARCHY_PATH/bin/omarchy-update-keyring")
  pacman-key --recv-keys "$key"
  pacman-key --lsign-key "$key"
  pacman -Syy --noconfirm > /dev/null
  pacman -Fy > /dev/null
  # All that Omarchy installs, with what those packages need, and of that the fonts.
  local base fonts
  mapfile -t base < <(grep -v '^#' "$OMARCHY_PATH/install/omarchy-base.packages" | grep .)
  pacman -Sp --noconfirm --print-format %n "${base[@]}" | sort -u > /tmp/all
  xargs pacman -Fl < /tmp/all | grep -E ' usr/share/fonts/.*\.(ttf|otf|ttc|t1|pfb|otb|pcf\.gz)$' | cut -d' ' -f1 | sort -u > /tmp/fonts
  mapfile -t fonts < /tmp/fonts
  echo "A new Omarchy has $(wc -l < /tmp/all) packages. Those with fonts: ${fonts[*]}"
  pacman -Syuu --noconfirm glibc hyprland mesa grim seatd dbus sudo git jq python python-pillow gnome-keyring libsecret fontconfig \
    libxkbcommon xdg-desktop-portal-gtk xdg-desktop-portal-hyprland dconf gsettings-desktop-schemas gnome-themes-extra \
    adwaita-cursors "${fonts[@]}" > /tmp/packages.log 2>&1 || { tail -40 /tmp/packages.log; exit 1; }
  cp "$OMARCHY_PATH/default/fontconfig/conf.avail/50-omarchy.conf" /etc/fonts/conf.d/
  fc-cache -f
  # An app takes any font it finds, so no other may be here.
  fc-list : file | sed 's/: *$//' | xargs -d '\n' pacman -Qqo | sort -u > /tmp/here
  if comm -13 /tmp/fonts /tmp/here | grep .; then
    echo "These fonts aren't Omarchy's" >&2
    exit 1
  fi
  echo "en_US.UTF-8 UTF-8" > /etc/locale.gen
  locale-gen > /dev/null
  app=$package/AppRun
}

case $system in
  gnome)
    desktop=GNOME
    # Fedora Workstation has these fonts with its office programs. Mail asks for Arial,
    # and they stand in for it.
    fedora gnome-shell gnome-backgrounds xdg-desktop-portal-gnome xdg-desktop-portal-gtk liberation-sans-fonts \
      liberation-serif-fonts liberation-mono-fonts
    ;;
  kde)
    desktop=KDE
    fedora plasma-desktop plasma-workspace plasma-workspace-wallpapers kwin kscreen libkscreen kde-gtk-config kf6-kded \
      gsettings-desktop-schemas dconf xdg-desktop-portal-kde xdg-desktop-portal-gtk qt6-qttools
    # A new Plasma greets with a window of its own.
    rm -f /usr/bin/plasma-welcome
    ;;
  omarchy)
    desktop=Hyprland
    omarchy
    ;;
  *)
    echo "There is no $system here" >&2
    exit 2
    ;;
esac

useradd -m alex
echo 'alex ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/alex
install -d -o alex -m 700 /run/user/1000
install -d -o alex /home/alex/.cache
mkdir -p "$pictures"
chown -R alex "$pictures" ${OMARCHY_PATH:+"$OMARCHY_PATH"}
if [[ $system == omarchy ]]; then
  # Hyprland gets the graphics device from it.
  seatd -u alex > /dev/null 2>&1 &
else
  # The desktops ask the system's own bus for who has signed in.
  mkdir -p /run/dbus
  dbus-daemon --system --fork
  python3 -m dbusmock --system --template logind > /dev/null 2>&1 &
fi
sleep 2
sudo -u alex env HOME=/home/alex USER=alex XDG_RUNTIME_DIR=/run/user/1000 XDG_CURRENT_DESKTOP=$desktop XDG_SESSION_TYPE=wayland \
  LANG=en_US.UTF-8 LC_ALL=en_US.UTF-8 TZ=UTC PYTHONDONTWRITEBYTECODE=1 ${OMARCHY_PATH:+"OMARCHY_PATH=$OMARCHY_PATH"} \
  GITHUB_ACTIONS="$GITHUB_ACTIONS" RUNNER_ENVIRONMENT="$RUNNER_ENVIRONMENT" \
  dbus-run-session -- python3 -u "$here/photograph.py" "$app" "$pictures" "$system"
