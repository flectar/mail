#!/usr/bin/env bash
# Check the export options scripts/ios-app-store.py writes against
# `xcodebuild -help`, which documents them, on the Xcode the iOS build uses.
# It needs no signing identity, so CI runs it on pull requests.
set -euo pipefail

project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

xcodebuild -version
xcodebuild -help > "$work/help.txt" 2>&1 || true
# The section on export options, for the log.
sed -n '/Available keys for -exportOptionsPlist/,$p' "$work/help.txt"

keys="$(python3 -I -B - "$project_dir/scripts/ios-app-store.py" <<'EOF'
import importlib.util, sys
spec = importlib.util.spec_from_file_location("ios_app_store", sys.argv[1])
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
print("\n".join(module.OPTION_KEYS))
EOF
)"
missing=()
while IFS= read -r key; do
  if ! grep -Eq "^[[:space:]]+${key}[[:space:]]*:" "$work/help.txt"; then
    missing+=("$key")
  fi
done <<<"$keys"
# The command and the API key options the upload uses.
for flag in -exportArchive -authenticationKeyPath -authenticationKeyID -authenticationKeyIssuerID; do
  if ! grep -Eq -- "(^|[[:space:]])$flag([[:space:]]|$)" "$work/help.txt"; then
    missing+=("flag $flag")
  fi
done
for value in app-store-connect upload export manual; do
  if ! grep -Eq "(^|[^-[:alnum:]])$value([^-[:alnum:]]|$)" "$work/help.txt"; then
    missing+=("value $value")
  fi
done
if [[ ${#missing[@]} -gt 0 ]]; then
  printf 'xcodebuild -help documents no %s.\n' "${missing[@]}" >&2
  exit 1
fi

# The plists themselves must be ones plutil reads.
for destination in export upload; do
  python3 -I "$project_dir/scripts/ios-app-store.py" export-options "$work/$destination.plist" \
    --team AB12CD34EF --profile 00000000-1111-2222-3333-444444444444 --destination "$destination" --internal-only
  plutil -lint "$work/$destination.plist"
done
printf 'xcodebuild documents every export option and flag the App Store upload uses.\n'
