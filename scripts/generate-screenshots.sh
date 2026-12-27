#!/usr/bin/env bash
# Draws the app's own look, to see a change before it is released. The README's
# pictures are photographs of the released app instead (scripts/photographs), so
# don't commit those this puts in resources/screenshots. Only mobile-agenda and
# tablet-agenda there still come from here.
set -euo pipefail

repo_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ui="$repo_dir/ui/app.slint"
output_dir="$repo_dir/resources/screenshots"
temporary_dir="$(mktemp -d)"
temporary_ui=""
# The open message's tiles are the reader global's default (#254), so each
# render compiles them into reader-ui.slint and puts the original back.
reader_ui="$repo_dir/ui/reader-ui.slint"
reader_ui_original="$temporary_dir/reader-ui.slint"
cp "$reader_ui" "$reader_ui_original"
# The reader opens a conversation scrolled to the open message. The pictures
# of a conversation show it from its first message, so their renders start
# there and put the original back too.
reading_pane="$repo_dir/ui/views/mail-reading-pane.slint"
reading_pane_original="$temporary_dir/mail-reading-pane.slint"
opening_scroll="private property <length> header-scroll-y: min(0px, message-fade.fade-height - root.selected-header-y);"
cp "$reading_pane" "$reading_pane_original"
grep -qF "$opening_scroll" "$reading_pane" || {
  echo "ui/views/mail-reading-pane.slint no longer has: $opening_scroll" >&2
  exit 1
}
trap 'cp "$reader_ui_original" "$reader_ui"; cp "$reading_pane_original" "$reading_pane"; rm -rf "$temporary_dir"; test -z "$temporary_ui" || rm -f "$temporary_ui"' EXIT

command -v slint-viewer >/dev/null 2>&1 || {
  echo "slint-viewer 1.19+ is required" >&2
  exit 1
}
command -v cargo >/dev/null 2>&1 || {
  echo "Cargo is required to generate sender favicons and window controls" >&2
  exit 1
}
command -v jq >/dev/null 2>&1 || {
  echo "jq is required to prepare screenshot fixtures" >&2
  exit 1
}

slint-viewer --edition 1.19 --project-root "$repo_dir" --check "$ui"

# shellcheck source=scripts/screenshot-data.sh
source "$repo_dir/scripts/screenshot-data.sh"

favicon_dir="$temporary_dir/favicons"
fetch_sender_favicons "$favicon_dir"

# The reader renders the demo message once per theme preset and scheme, at
# the reading pane's width, so dark screenshots show the adapted body.
echo "Rendering demo-email bodies"
prepare_data email 1320 800 light
FLECTAR_SCREENSHOT_DATA="$temporary_dir/email.json" \
FLECTAR_EMAIL_SCREENSHOTS="$email_dir" cargo test --quiet --locked \
  -p flectar-mail --lib screenshot_email::email_screenshots -- --ignored --exact

# Desktop screenshots that still need their macOS traffic lights.
macos_screenshots=()

render() {
  local output_name="$1"
  local width="$2"
  local height="$3"
  local theme="$4"
  local theme_preset="${6:-default}"
  local show_threads="${8:-false}"
  local style="fluent"
  local data_file="$temporary_dir/$output_name.json"
  local email_tiles
  [[ "$theme" != "dark" ]] || style="fluent-dark"
  temporary_ui="$(mktemp "$repo_dir/ui/.screenshot-app.XXXXXX.slint")"
  prepare_data "$@"

  # Compile the body images into the preview. Runtime image properties can
  # still be empty when the headless viewer takes its first snapshot.
  email_tiles="$(jq -r '
    [(.["ReaderUi.email_tiles"] // [])[] | "{image: @image-url(" + (.image | tojson)
      + "), y: " + (.y | tostring) + ", height: " + (.height | tostring) + "}"]
    | "[" + join(", ") + "]"
  ' "$data_file")"
  # Phone and tablet screenshots show the mobile app, which checks mail by
  # pulling the list down rather than with a toolbar button.
  local platform=""
  [[ "$output_name" == desktop-* ]] || platform="android"
  jq --arg platform "$platform" \
    'del(.["ReaderUi.email_tiles"]) | if $platform == "" then . else .["AppIcon.platform"] = $platform end' \
    "$data_file" > "$data_file.tmp"
  mv "$data_file.tmp" "$data_file"

  sed "s|in property <\[EmailTile\]> email_tiles: \[\];|in property <[EmailTile]> email_tiles: ${email_tiles};|" \
    "$reader_ui_original" > "$reader_ui"
  [[ "$show_threads" != true ]] ||
    sed "s|${opening_scroll}|private property <length> header-scroll-y: 0px;|" \
      "$reading_pane_original" > "$reading_pane"
  sed \
    -e "s/preferred-width: 1320px/preferred-width: ${width}px/" \
    -e "s/preferred-height: 800px/preferred-height: ${height}px/" \
    -e "s/in-out property <string> theme_mode: \"system\";/in-out property <string> theme_mode: \"${theme}\";\n    in-out property <string> screenshot_theme_preset: \"${theme_preset}\";/" \
    -e 's/    changed theme-mode => {/    init => {\n        AppTheme.preset = root.screenshot-theme-preset;\n        Palette.color-scheme = root.theme-mode == "dark" ? ColorScheme.dark\n            : root.theme-mode == "light" ? ColorScheme.light\n            : ColorScheme.unknown;\n    }\n\n    changed screenshot-theme-preset => { AppTheme.preset = root.screenshot-theme-preset; }\n\n    changed theme-mode => {/' \
    "$ui" > "$temporary_ui"

  echo "Rendering $output_name.png"
  SLINT_SCALE_FACTOR=2 slint-viewer \
    --edition 1.19 \
    --project-root "$repo_dir" \
    --style "$style" \
    --size "${width}x${height}" \
    --load-data "$data_file" \
    --screenshot "$output_dir/$output_name.png" \
    "$temporary_ui"
  [[ "$output_name" != desktop-* ]] || macos_screenshots+=("$output_dir/$output_name.png")
  cp "$reader_ui_original" "$reader_ui"
  cp "$reading_pane_original" "$reading_pane"
  rm -f "$temporary_ui"
  temporary_ui=""
}

# Set SCREENSHOT_ONLY to one or more comma-separated output names when
# refreshing selected assets.
render_selected() {
  local output_name="$1"
  local screenshot_only="${SCREENSHOT_ONLY:-}"
  if [[ -z "$screenshot_only" || ",${screenshot_only}," == *",${output_name},"* ]]; then
    render "$@"
  fi
}

# desktop-light and desktop-dark are photographs of the released app, as are
# frameless/macos-* and frameless/windows-* (scripts/photographs).
render_selected desktop-profiles-light 1320 800 light default default mail false true
render_selected desktop-profiles-dark 1320 800 dark default default mail false true
render_selected desktop-thread-light 1320 800 light default default mail true
render_selected desktop-thread-dark 1320 800 dark default default mail true
render_selected desktop-tabs-light 1320 800 light default default mail false false "" week showcase
render_selected desktop-tabs-dark 1320 800 dark default default mail false false "" week showcase
render_selected desktop-minimal-light 1320 800 light minimal
render_selected desktop-minimal-dark 1320 800 dark minimal
render_selected desktop-teal-light 1320 800 light default teal
render_selected desktop-green-light 1320 800 light default green
render_selected desktop-purple-light 1320 800 light default purple
render_selected desktop-teal-dark 1320 800 dark default teal
render_selected desktop-green-dark 1320 800 dark default green
render_selected desktop-purple-dark 1320 800 dark default purple
render_selected desktop-calendar-light 1320 800 light default default calendar
render_selected desktop-calendar-dark 1320 800 dark default default calendar
render_selected desktop-contacts-light 1320 800 light default default contacts
render_selected desktop-contacts-dark 1320 800 dark default default contacts
render_selected desktop-files-light 1320 800 light default default files
render_selected desktop-files-dark 1320 800 dark default default files
render_selected desktop-storage-light 1320 800 light default default mail false false Data
render_selected desktop-storage-dark 1320 800 dark default default mail false false Data
render_selected mobile-light 390 844 light
render_selected mobile-dark 390 844 dark

render_selected desktop-agenda-light 1320 800 light default default calendar false false "" agenda
render_selected desktop-agenda-dark 1320 800 dark default default calendar false false "" agenda
render_selected tablet-agenda-light 768 1024 light default default calendar false false "" agenda
render_selected tablet-agenda-dark 768 1024 dark default default calendar false false "" agenda
render_selected mobile-agenda-light 390 844 light default default calendar false false "" agenda
render_selected mobile-agenda-dark 390 844 dark default default calendar false false "" agenda

if (( ${#macos_screenshots[@]} > 0 )); then
  cargo run --quiet --example paint-screenshot-traffic-lights -- "${macos_screenshots[@]}"
fi

# The integrated window frame is rendered from the real application window
# by an ignored test, because each platform's window controls are chosen at
# runtime rather than in the static Slint preview.
if [[ -z "${SCREENSHOT_ONLY:-}" || ",${SCREENSHOT_ONLY}," == *",frameless,"* ]]; then
  echo "Rendering frameless/*.png"
  prepare_data frameless 1320 800 light
  FLECTAR_SCREENSHOT_DATA="$temporary_dir/frameless.json" \
  FLECTAR_FRAMELESS_SCREENSHOTS="$output_dir/frameless" cargo test --quiet --locked \
    -p flectar-mail --lib screenshot_frameless::frameless_screenshots -- --ignored --exact
fi
