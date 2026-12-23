# The fixture every screenshot shows, for the screenshot scripts, which source
# this file once repo_dir and temporary_dir are set. favicon_dir, which the
# script sets, is where a render's data says the senders' icons are: a full
# path, or one from the data file's own directory.

fixture="$repo_dir/resources/screenshots/demo-data.json"
# Where a script that renders the demo message with the reader puts it.
email_dir="$temporary_dir/email"

# The PDF preview is an SVG fixture, not a rendered PDF. Derive its dark
# paper, ink, rules, and accent colors. Real PDF previews retain the
# document's original colors.
pdf_preview_light="$repo_dir/resources/screenshots/demo-pdf-preview.svg"
pdf_preview_dark="$temporary_dir/demo-pdf-preview-dark.svg"
sed \
  -e 's/#FFFFFF/#202328/g' \
  -e 's/#20262D/#ECEFF3/g' \
  -e 's/#475361/#C0C7D0/g' \
  -e 's/#626E7B/#A5AFBB/g' \
  -e 's/#C8D0D9/#46515E/g' \
  -e 's/#17365D/#A7C7F0/g' \
  -e 's/#EEF2F6/#2C343E/g' \
  "$pdf_preview_light" > "$pdf_preview_dark"

# A path as this system's own programs take it. Git's shell on Windows names
# files its own way.
native_path() {
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -m "$1"
  else
    printf '%s\n' "$1"
  fi
}

# Fetch the icon of every sender in the fixture into the directory $1, as the
# app shows them. Further arguments are cargo's, such as a look's feature, so
# that this builds what the script builds next.
fetch_sender_favicons() {
  local directory="$1"
  shift
  local addresses=()
  local address
  while IFS= read -r address; do
    # jq ends its lines as the system does.
    addresses+=("${address%$'\r'}")
  done < <(
    jq -r '[.selected_address, (.emails[].address), (.thread_messages[]? | select(.outgoing | not) | .address)] | unique[]' "$fixture"
  )
  # Written so that no further argument is none in an old bash too.
  cargo run --quiet ${1+"$@"} --example generate-screenshot-favicons -- \
    "$(native_path "$directory")" "${addresses[@]}"
}

prepare_data() {
  local output_name="$1"
  local width="$2"
  local height="$3"
  local theme="$4"
  local workspace_layout="${5:-default}"
  local theme_preset="${6:-default}"
  local active_view="${7:-mail}"
  local show_threads="${8:-false}"
  local show_account_markers="${9:-false}"
  local settings_tab="${10:-}"
  local calendar_mode="${11:-week}"
  local tab_strip="${12:-default}"
  local window_frame=""
  local data_file="$temporary_dir/$output_name.json"
  local email_file="$email_dir/demo-email-$theme_preset-$theme.json"
  local email="null"
  local pdf_preview="$pdf_preview_light"
  [[ "$theme" != "dark" ]] || pdf_preview="$pdf_preview_dark"
  # Desktop screenshots show the integrated macOS frame; the traffic lights
  # are painted after rendering because AppKit draws them natively.
  [[ "$output_name" != desktop-* ]] || window_frame="macos"
  [[ ! -f "$email_file" ]] || email="$(<"$email_file")"

  jq \
    --arg theme "$theme" \
    --arg workspace_layout "$workspace_layout" \
    --arg theme_preset "$theme_preset" \
    --arg active_view "$active_view" \
    --arg calendar_mode "$calendar_mode" \
    --arg settings_tab "$settings_tab" \
    --arg tab_strip "$tab_strip" \
    --arg window_frame "$window_frame" \
    --arg favicon_dir "$favicon_dir" \
    --arg pdf_preview "$pdf_preview" \
    --argjson show_threads "$show_threads" \
    --argjson show_account_markers "$show_account_markers" \
    --argjson email "$email" \
    -f "$repo_dir/scripts/prepare-screenshot-data.jq" "$fixture" > "$data_file"

}
