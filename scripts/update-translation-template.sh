#!/usr/bin/env bash
# Regenerates the translation template from the .slint sources. Only the
# template lives in this repository's pull requests; Weblate merges it into
# lang/*/LC_MESSAGES/flectar-mail.po with its msgmerge add-on.
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
template="$repo_root/lang/flectar-mail.pot"
output=${1:-$template}
command -v slint-tr-extractor >/dev/null || {
  echo "slint-tr-extractor 1.19.0 is required" >&2
  exit 1
}

work_dir=$(mktemp -d)
trap 'rm -rf -- "$work_dir"' EXIT
cd "$repo_root"

# Preview and screenshot scripts use temporary hidden .slint files. Byte
# order, as CI sorts, whatever the locale: others put ai.slint before
# ai-summary.slint.
find ui -type f -name '*.slint' ! -name '.*' -print0 \
  | LC_ALL=C sort -z >"$work_dir/sources"
extract=(slint-tr-extractor --no-default-translation-context
  --package-name flectar-mail --package-version 0.1.0)
xargs -0 "${extract[@]}" -o "$work_dir/flectar-mail.pot" <"$work_dir/sources"

# Name the files behind each string without line numbers, one "#:" line per
# file in the order above. A line number moves whenever code above the string
# does, so two pull requests editing one .slint file would both rewrite the
# template and conflict (gettext's --add-location=file).
#
# The names come from a run on each file alone. The extractor's PO writer
# (rspolib 0.1.2) drops a reference each time it wraps a "#:" line, so the run
# above names only some of the files behind a common string, and which ones
# depends on how many digits their line numbers have. It always keeps an
# entry's first reference, and that is all a one-file run needs.
singles=()
while IFS= read -r -d '' file; do
  single="$work_dir/single-${#singles[@]}.pot"
  "${extract[@]}" -o "$single" "$file"
  singles+=("$single")
done <"$work_dir/sources"
awk -v full="$work_dir/flectar-mail.pot" '
  # An entry runs to the next blank line. Its msgctxt, msgid and msgid_plural
  # lines name it, and every run of the extractor writes them alike.
  function flush(   i) {
    if (current == full) {
      for (i = 1; i <= lines; i++) {
        if (entry[i] !~ /^#: /) print entry[i]
        else if (!placed) {
          placed = 1
          if (key in files) printf "%s", files[key]
          else { print "No one-file run has this string:\n" key | "cat 1>&2"; failed = 1 }
        }
      }
    } else if (source != "") files[key] = files[key] "#: " source "\n"
    lines = 0; key = ""; source = ""; placed = 0; part = 0
  }
  FNR == 1 { flush(); current = FILENAME }
  /^$/ { flush(); if (current == full) print; next }
  {
    entry[++lines] = $0
    if (source == "" && /^#: /) { source = $2; sub(/:[0-9]+$/, "", source) }
    if (/^msgstr/) part = 2
    else if (!part && /^(msgctxt|msgid) /) part = 1
    if (part == 1) key = key $0 "\n"
  }
  END { flush(); if (failed) exit 1 }
' "${singles[@]}" "$work_dir/flectar-mail.pot" >"$work_dir/located.pot"
mv "$work_dir/located.pot" "$work_dir/flectar-mail.pot"

# Keep the committed creation date so that unchanged strings give an
# unchanged template; Weblate copies this header into every catalog.
creation_date=$(grep -m1 '^"POT-Creation-Date:' "$template" || true)
if [[ -n $creation_date ]]; then
  CREATION_DATE=$creation_date awk '
    !done && /^"POT-Creation-Date:/ { print ENVIRON["CREATION_DATE"]; done = 1; next }
    { print }
  ' "$work_dir/flectar-mail.pot" >"$work_dir/dated.pot"
  mv "$work_dir/dated.pot" "$work_dir/flectar-mail.pot"
fi
mv "$work_dir/flectar-mail.pot" "$output"
