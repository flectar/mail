#!/usr/bin/env bash
# ci-swap.sh on [GIB] | off
#
# A release build of the app crate peaks near 25 GiB, the debug build for the
# Android tests near 16, and a hosted Linux runner has 16 for everything, so
# without swap the kernel kills rustc. Swap gives it room, and
# scripts/ci-build-scope.sh keeps the build from swapping out the runner's
# agent. "on" adds a swap file of GIB gibibytes (8 by default) when the disk
# can spare it with plenty left for the build. Where the kernel has zram, it
# first adds 12 GiB of compressed swap in memory: the build's pages compress
# about 4:1, so most of the overflow stays off the disk, and the runner no
# longer stalls on swap I/O near the peak. The file stays behind it. "off"
# removes both again, for steps that measure memory and must not use swap.
#
# The file goes in the runner's temporary directory, which is on the
# runner's own disk in container jobs too: swap can't live on a container's
# overlay filesystem, and a container job needs --privileged to turn it on.
# For zram it also needs kmod and the host's /lib/modules mounted.
set -euo pipefail

swapfile="${RUNNER_TEMP:-/tmp}/swapfile-release-build"
# Names the zram device "on" added, for "off".
zram_record="${RUNNER_TEMP:-/tmp}/zram-release-build"

as_root() {
  if ((EUID == 0)); then
    "$@"
  else
    sudo "$@"
  fi
}

# Adds a 12 GiB zram device and prints its node. It uses the kernel's sysfs
# interface: zramctl resets the device first, which the kernel refuses while
# udev still has a new device open. A container's /dev only has the devices
# that existed when it started, so the node may need making too.
add_zram() {
  local id major minor
  # With num_devices=0 a first load makes no device; hot_add makes ours.
  as_root modprobe zram num_devices=0 2>/dev/null || return
  id=$(as_root cat /sys/class/zram-control/hot_add) || return
  echo zstd | as_root tee "/sys/block/zram$id/comp_algorithm" >/dev/null || return
  echo 12G | as_root tee "/sys/block/zram$id/disksize" >/dev/null || return
  if [[ ! -b /dev/zram$id ]]; then
    IFS=: read -r major minor <"/sys/block/zram$id/dev" || return
    as_root mknod -m 0660 "/dev/zram$id" b "$major" "$minor" || return
  fi
  echo "/dev/zram$id"
}

case "${1:-}" in
on)
  size=${2:-8}
  # Where zram can't be loaded, the file is all the swap there is.
  if zram=$(add_zram); then
    as_root mkswap "$zram" >/dev/null
    as_root swapon --priority 100 "$zram"
    echo "$zram" >"$zram_record"
  else
    echo "No zram here; swapping to a file only"
  fi
  free=$(df --output=avail -BG "$(dirname "$swapfile")" | tail -1 | tr -dc 0-9)
  if ((free < size + 40)); then
    echo "::warning::Only ${free} GiB free; building without an extra swap file"
    exit 0
  fi
  # Written in full, not reserved with fallocate: on some of GitHub's runners
  # the disk is a snapshot, and swapping to blocks nobody has written yet
  # freezes the machine (actions/runner-images#15576).
  as_root dd if=/dev/zero of="$swapfile" bs=1M count="$((size * 1024))" oflag=direct status=none
  as_root chmod 600 "$swapfile"
  as_root mkswap "$swapfile" >/dev/null
  as_root swapon "$swapfile"
  swapon --show
  ;;
off)
  if swapon --show=NAME --noheadings | grep -qxF "$swapfile"; then
    as_root swapoff "$swapfile"
  fi
  as_root rm -f "$swapfile"
  if [[ -f "$zram_record" ]]; then
    zram=$(<"$zram_record")
    as_root swapoff "$zram"
    echo "${zram#/dev/zram}" | as_root tee /sys/class/zram-control/hot_remove >/dev/null
    rm -f "$zram_record"
  fi
  ;;
*)
  echo "usage: $0 on [GIB] | off" >&2
  exit 2
  ;;
esac
