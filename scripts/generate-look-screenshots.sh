#!/usr/bin/env bash
# The pictures of one look for the README's Looks, in resources/screenshots/looks:
#
#   scripts/generate-look-screenshots.sh [material|apple]
#
# Without a name it takes those of Omarchy's look, which the default build
# shows. The real application window draws them with the fixture of the other
# screenshots (src/screenshot_looks.rs), on the system the look is made for,
# since that system has the look's font and its icons: Omarchy's on Linux and
# the Apple-style look's on a Mac. The Material-style look brings its own, so
# any system takes its pictures. The Windows-style look's are photographs of the
# released app instead (scripts/photographs).
#
# .github/workflows/look-screenshots.yml runs this for every look, each on a
# machine of its system.
set -euo pipefail

repo_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
output_dir="$repo_dir/resources/screenshots/looks"

look="${1:-}"
system="$(uname -s)"
features=()
case "$look" in
  "")
    [[ "$system" == Linux ]] || {
      echo "Omarchy runs on Linux, where the pictures of its look are taken" >&2
      exit 1
    }
    ;;
  material)
    features=(--features look-material)
    ;;
  apple)
    [[ "$system" == Darwin ]] || {
      echo "The Apple-style look's pictures are taken on a Mac" >&2
      exit 1
    }
    features=(--features look-apple)
    ;;
  *)
    echo "usage: generate-look-screenshots.sh [material|apple]" >&2
    exit 2
    ;;
esac

for tool in cargo jq; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "$tool is required" >&2
    exit 1
  }
done

temporary_dir="$(mktemp -d)"
trap 'rm -rf "$temporary_dir"' EXIT

# shellcheck source=scripts/screenshot-data.sh
source "$repo_dir/scripts/screenshot-data.sh"

# The data file names the senders' icons from its own directory.
fetch_sender_favicons "$temporary_dir/favicons" ${features[@]+"${features[@]}"}
favicon_dir="favicons"
prepare_data looks 1320 800 light

echo "Rendering looks/${look:-omarchy}-*.png"
FLECTAR_SCREENSHOT_DATA="$(native_path "$temporary_dir/looks.json")" \
FLECTAR_LOOK_SCREENSHOTS="$(native_path "$temporary_dir/pictures")" \
  cargo test --quiet --locked -p flectar-mail --lib ${features[@]+"${features[@]}"} \
  screenshot_looks::look_screenshots -- --ignored --exact

# A build that can't take its look's pictures has no such test, and cargo
# then reports success.
pictures=("$temporary_dir/pictures"/*.png)
[[ -f "${pictures[0]}" ]] || {
  echo "No pictures were taken" >&2
  exit 1
}
mkdir -p "$output_dir"
cp "${pictures[@]}" "$output_dir/"
