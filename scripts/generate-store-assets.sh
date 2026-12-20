#!/usr/bin/env bash
# Render the store listings' images from the app's current interface: Google
# Play's phone screenshots and feature graphic into
# fastlane/metadata/android/en-US/images, and the App Store's screenshots into
# fastlane/metadata/ios/en-US/screenshots. The app shows the invented inbox and
# contacts from resources/store, because neither store allows other brands'
# names and logos without permission. Run it after interface changes, as
# scripts/generate-screenshots.sh, and commit the images it writes.
#
# The feature graphic is set in Flectar's brand fonts, which stay in the
# private flectar.com repository and never enter this one. The render reads
# them from a checkout of it, FLECTAR_SITE or else flectar.com next to the
# main checkout of this repository. Without one, the script renders the
# screenshots and leaves the feature graphic as it is.
#
# Needs Cargo, which builds the app to draw the open message the way its
# reader does, slint-viewer 1.19 or newer, jq, resvg (cargo install resvg)
# and Chromium. Set CHROME when Chromium isn't google-chrome, chromium or
# chromium-browser on PATH.
set -euo pipefail

repo_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
store_dir="$repo_dir/resources/store"
images_dir="$repo_dir/fastlane/metadata/android/en-US/images"
app_store_dir="$repo_dir/fastlane/metadata/ios/en-US/screenshots"
ui="$repo_dir/ui/app.slint"
google_sans="$repo_dir/resources/fonts/google-sans-flex/GoogleSansFlex-VariableFont_GRAD,ROND,opsz,slnt,wdth,wght.ttf"
temporary_dir="$(mktemp -d)"
temporary_ui=""
trap 'rm -rf "$temporary_dir"; test -z "$temporary_ui" || rm -f "$temporary_ui"' EXIT

for tool in cargo slint-viewer jq resvg; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "$tool is required" >&2
    exit 1
  }
done
chrome="${CHROME:-}"
for candidate in google-chrome chromium chromium-browser; do
  [[ -n "$chrome" ]] || chrome="$(command -v "$candidate" || true)"
done
[[ -n "$chrome" ]] || {
  echo "Chromium is required; set CHROME to its executable" >&2
  exit 1
}

# Worktrees share the main checkout's git directory, so flectar.com is found
# next to the main checkout from any of them.
site="${FLECTAR_SITE:-}"
if [[ -z "$site" ]]; then
  git_dir="$(git -C "$repo_dir" rev-parse --path-format=absolute --git-common-dir 2>/dev/null ||
    echo "$repo_dir/.git")"
  site="$(dirname "$(dirname "$git_dir")")/flectar.com"
fi
brand_fonts="$site/src/assets/fonts"
if [[ -f "$brand_fonts/FlectarSerif-Regular.woff2" && -f "$brand_fonts/FlectarGrotesk-VF.woff2" ]]; then
  feature_graphic=true
elif [[ -n "${FLECTAR_SITE:-}" ]]; then
  echo "FLECTAR_SITE has no Flectar Serif and Flectar Grotesk in src/assets/fonts" >&2
  exit 1
else
  feature_graphic=false
fi

slint-viewer --edition 1.19 --project-root "$repo_dir" --check "$ui"
# The App Store's screenshots keep the app clear of iOS's status bar and home
# indicator through the window's safe area, which ui/app.slint reads.
grep -q 'root\.safe-area-insets\.top' "$ui" || {
  echo "ui/app.slint no longer reads root.safe-area-insets, which write_ui sets for iOS" >&2
  exit 1
}

# The sender pictures, named after the domains the screenshot data looks up.
senders="$temporary_dir/senders"
mkdir -p "$senders"
for svg in "$store_dir"/senders/*.svg; do
  resvg --width 128 --height 128 "$svg" "$senders/$(basename "$svg" .svg).png"
done

# The list screenshots open the first message; the reader's opens the
# airline's check-in email, resources/store/store-email.html.
data="$temporary_dir/store-data.json"
message_data="$temporary_dir/store-message-data.json"
jq --arg open "" -f "$store_dir/store-data.jq" "$repo_dir/resources/screenshots/demo-data.json" > "$data"
jq --arg open hello@kite.example -f "$store_dir/store-data.jq" \
  "$repo_dir/resources/screenshots/demo-data.json" > "$message_data"
# slint-viewer drops a whole list when one of its pictures is missing.
missing="$(jq -r '[.selected_address, .emails[].address, .contacts[].email]
  | map(split("@") | last) | unique[]' "$data" "$message_data" | sort -u | while read -r domain; do
  [[ -f "$senders/$domain.png" ]] || printf '%s ' "$domain"
done)"
if [[ -n "$missing" ]]; then
  echo "resources/store/senders has no picture for: $missing" >&2
  exit 1
fi

# capture PAGE WIDTH HEIGHT SCALE OUTPUT
# WIDTH and HEIGHT are in CSS pixels; the image is SCALE times larger. Where
# the page draws nothing, the image is transparent.
capture() {
  local page="$1" width="$2" height="$3" scale="$4" output="$5"
  "$chrome" --headless=new --no-sandbox --disable-gpu --hide-scrollbars \
    --force-device-scale-factor="$scale" --window-size="$width,$height" \
    --default-background-color=00000000 --virtual-time-budget=5000 \
    --screenshot="$output" "file://$page" >/dev/null 2>&1
}

# prepare NAME PLATFORM THEME VIEW CALENDAR_MODE DATA [EMAIL]
# Writes what slint-viewer loads for one screenshot to $temporary_dir/NAME,
# laid out as on PLATFORM, android or ios. EMAIL is the reader's projection of
# the open message's body.
prepare() {
  local name="$1" platform="$2" theme="$3" view="$4" calendar_mode="$5" source="$6" email="${7:-null}"
  mkdir -p "$temporary_dir/$name"
  jq \
    --arg theme "$theme" \
    --arg workspace_layout default \
    --arg theme_preset default \
    --arg active_view "$view" \
    --arg calendar_mode "$calendar_mode" \
    --arg settings_tab "" \
    --arg tab_strip default \
    --arg window_frame "" \
    --arg favicon_dir "$senders" \
    --arg pdf_preview "$repo_dir/resources/screenshots/demo-pdf-preview.svg" \
    --argjson show_threads false \
    --argjson show_account_markers false \
    --argjson email "$email" \
    -f "$repo_dir/scripts/prepare-screenshot-data.jq" "$source" |
    jq --arg senders "$senders" --arg platform "$platform" -f "$store_dir/store-view.jq" \
      > "$temporary_dir/$name/data.json"
}

# write_ui WIDTH HEIGHT PAGE THEME [TOP BOTTOM]
# Writes the app's window to $temporary_ui as slint-viewer draws it for one
# screenshot: WIDTH x HEIGHT dp, the mail workspace on PAGE, in THEME, and
# keeping TOP and BOTTOM dp clear, as iOS asks an app to keep clear of its
# status bar and home indicator.
write_ui() {
  local width="$1" height="$2" page="$3" theme="$4" top="${5:-0}" bottom="${6:-0}"
  temporary_ui="$(mktemp "$repo_dir/ui/.store-app.XXXXXX.slint")"
  sed \
    -e "s/preferred-width: 1320px/preferred-width: ${width}px/" \
    -e "s/preferred-height: 800px/preferred-height: ${height}px/" \
    -e "s/private property <string> mail-compact-page: \"list\";/private property <string> mail-compact-page: \"${page}\";/" \
    -e "s/in-out property <string> theme_mode: \"system\";/in-out property <string> theme_mode: \"${theme}\";/" \
    -e "s/root\.safe-area-insets\.top/${top}px/g" \
    -e "s/root\.safe-area-insets\.bottom/${bottom}px/g" \
    -e "s/root\.safe-area-insets\.left/0px/g" \
    -e "s/root\.safe-area-insets\.right/0px/g" \
    -e 's/    changed theme-mode => {/    init => {\n        Palette.color-scheme = root.theme-mode == "dark" ? ColorScheme.dark\n            : root.theme-mode == "light" ? ColorScheme.light\n            : ColorScheme.unknown;\n    }\n\n    changed theme-mode => {/' \
    "$ui" > "$temporary_ui"
}

# shot NAME THEME [PAGE]
# Renders the app from NAME's data at 400 x 820 dp, two pixels per dp, puts it
# on a phone's screen and that on the 1080 x 1920 canvas, the 9:16 that Play
# asks for. With PAGE "message", the phone shows the reader, not the list.
shot() {
  local name="$1" theme="$2" page="${3:-list}"
  local style="fluent" directory="$temporary_dir/$name"
  [[ "$theme" != dark ]] || style="fluent-dark"

  write_ui 400 820 "$page" "$theme"
  echo "Rendering $name"
  SLINT_SCALE_FACTOR=2 slint-viewer \
    --edition 1.19 \
    --project-root "$repo_dir" \
    --style "$style" \
    --size 400x820 \
    --load-data "$directory/data.json" \
    --screenshot "$directory/app.png" \
    "$temporary_ui"
  rm -f "$temporary_ui"
  temporary_ui=""

  cp "$store_dir/screen.html" "$store_dir/screenshot.html" "$directory/"
  cp "$google_sans" "$directory/GoogleSansFlex.ttf"
  capture "$directory/screen.html#$theme" 400 860 2 "$directory/screen.png"
  capture "$directory/screenshot.html" 1080 1920 1 "$directory/screenshot.png"
  python3 "$repo_dir/scripts/png-opaque.py" "$directory/screenshot.png" "$images_dir/phoneScreenshots/$name.png"
}

# The App Store's screens: the kind of device, the whole screen in points, its
# pixels per point, and the points iOS asks an app to keep clear for the status
# bar above it and the home indicator below. The iPhones with 6.9" and 6.3"
# displays are the iPhone 17 Pro Max and 17 Pro, and the 13" iPad is an iPad
# Pro, in landscape.
app_store_screen() {
  case "$1" in
    iphone-6.9) echo "iphone 440 956 3 62 34" ;;
    iphone-6.3) echo "iphone 402 874 3 62 34" ;;
    ipad-13) echo "ipad 1376 1032 2 24 20" ;;
    *)
      echo "No App Store screen is named $1" >&2
      return 1
      ;;
  esac
}

# ios_shot SCREEN NAME THEME [PAGE]
# Renders the app from the data prepared as SCREEN/NAME on the whole of the
# App Store screen SCREEN, as iOS shows it: the app's ground reaches the
# screen's edges, under the status bar and home indicator iOS draws over it.
ios_shot() {
  local screen="$1" name="$2" theme="$3" page="${4:-list}"
  local spec kind width height scale top bottom
  spec="$(app_store_screen "$screen")"
  read -r kind width height scale top bottom <<<"$spec"
  local style="fluent" directory="$temporary_dir/$screen/$name"
  [[ "$theme" != dark ]] || style="fluent-dark"

  write_ui "$width" "$height" "$page" "$theme" "$top" "$bottom"
  echo "Rendering $screen/$name"
  SLINT_SCALE_FACTOR="$scale" slint-viewer \
    --edition 1.19 \
    --project-root "$repo_dir" \
    --style "$style" \
    --size "${width}x${height}" \
    --load-data "$directory/data.json" \
    --screenshot "$directory/app.png" \
    "$temporary_ui"
  rm -f "$temporary_ui"
  temporary_ui=""

  cp "$store_dir/ios-screen.html" "$directory/"
  cp "$google_sans" "$directory/GoogleSansFlex.ttf"
  capture "$directory/ios-screen.html#$kind-$theme" "$width" "$height" "$scale" "$directory/screen.png"
  python3 "$repo_dir/scripts/png-opaque.py" "$directory/screen.png" "$app_store_dir/$screen/$name.png"
}

prepare 1-inbox android light mail week "$data"
prepare 3-calendar android light calendar agenda "$data"
prepare 4-contacts android light contacts week "$data"
prepare 5-inbox-dark android dark mail week "$data"

# The open message's body, drawn by the app's own reader at the width each
# phone and tablet lays it out at, as scripts/generate-screenshots.sh does for
# the README's screenshots.
prepare 2-message android light mail week "$message_data"
echo "Rendering the open message's body"
FLECTAR_SCREENSHOT_DATA="$temporary_dir/2-message/data.json" \
FLECTAR_EMAIL_SCREENSHOTS="$temporary_dir/email" cargo test --quiet --locked \
  --manifest-path "$repo_dir/Cargo.toml" -p flectar-mail --lib \
  screenshot_email::store_email_screenshot -- --ignored --exact
prepare 2-message android light mail week "$message_data" "$(<"$temporary_dir/email/store-email.json")"

# Play shows the screenshots in file name order.
mkdir -p "$images_dir/phoneScreenshots"
rm -f "$images_dir"/phoneScreenshots/*.png
shot 1-inbox light
shot 2-message light message
shot 3-calendar light
shot 4-contacts light
shot 5-inbox-dark dark

# The App Store shows a screen's screenshots in the order they are uploaded,
# file name order here. An iPad shows the list beside the reader, so its mail
# opens the airline's message.
for screen in iphone-6.9 iphone-6.3 ipad-13; do
  mkdir -p "$app_store_dir/$screen"
  rm -f "$app_store_dir/$screen"/*.png
done
for screen in iphone-6.9 iphone-6.3; do
  prepare "$screen/1-inbox" ios light mail week "$data"
  prepare "$screen/2-message" ios light mail week "$message_data" \
    "$(<"$temporary_dir/email/store-email-$screen.json")"
  prepare "$screen/3-calendar" ios light calendar agenda "$data"
  prepare "$screen/4-contacts" ios light contacts week "$data"
  prepare "$screen/5-inbox-dark" ios dark mail week "$data"
  ios_shot "$screen" 1-inbox light
  ios_shot "$screen" 2-message light message
  ios_shot "$screen" 3-calendar light
  ios_shot "$screen" 4-contacts light
  ios_shot "$screen" 5-inbox-dark dark
done
prepare ipad-13/1-inbox ios light mail week "$message_data" \
  "$(<"$temporary_dir/email/store-email-ipad-13.json")"
prepare ipad-13/2-calendar ios light calendar week "$data"
prepare ipad-13/3-contacts ios light contacts week "$data"
prepare ipad-13/4-inbox-dark ios dark mail week "$message_data" \
  "$(<"$temporary_dir/email/store-email-ipad-13-dark.json")"
ios_shot ipad-13 1-inbox light
ios_shot ipad-13 2-calendar light
ios_shot ipad-13 3-contacts light
ios_shot ipad-13 4-inbox-dark dark

# The brand fonts are copied for the render only and leave with the
# temporary directory.
if [[ "$feature_graphic" == true ]]; then
  graphic="$temporary_dir/graphic"
  mkdir -p "$graphic/fonts"
  cp "$store_dir/feature-graphic.html" "$temporary_dir/1-inbox/screen.png" "$graphic/"
  cp "$repo_dir/resources/app-icon/flectar-mail-masked.svg" "$graphic/icon.svg"
  cp "$brand_fonts/FlectarSerif-Regular.woff2" "$brand_fonts/FlectarGrotesk-VF.woff2" "$graphic/fonts/"
  echo "Rendering the feature graphic"
  capture "$graphic/feature-graphic.html" 1024 500 1 "$temporary_dir/feature-graphic.png"
  python3 "$repo_dir/scripts/png-opaque.py" "$temporary_dir/feature-graphic.png" "$images_dir/featureGraphic.png"
else
  echo "Left the feature graphic as it is, since its brand fonts need a flectar.com checkout (FLECTAR_SITE)" >&2
fi

python3 "$repo_dir/scripts/check-store-listing.py"
