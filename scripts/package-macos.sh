#!/usr/bin/env bash
set -euo pipefail
# set -e then exits with the failed command's status.
trap 'printf "macOS packaging failed at line %s: %s\n" "$LINENO" "$BASH_COMMAND" >&2' ERR

project_dir="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
[[ -z "${FLECTAR_OUTLOOK_WEB_TRIAL:-}" ]] || { echo "FLECTAR_OUTLOOK_WEB_TRIAL is set. A build for a trial never becomes a package." >&2; exit 1; }
binary_path="${1:-$project_dir/target/release/flectar-mail}"
output_dir="${2:-$project_dir/target/macos}"
architecture="${3:-$(uname -m)}"
# The app built again in the Apple-style look, as a library that the program
# loads when Settings chose that look (src/system_look.rs). Releases give it.
# Without it the app has its own look alone.
look_library="${4:-}"
case "$architecture" in
  arm64|aarch64)
    asset_architecture="arm64"
    mach_architecture="arm64"
    pdfium_target="mac-arm64"
    ;;
  x64|x86_64|amd64)
    asset_architecture="x64"
    mach_architecture="x86_64"
    pdfium_target="mac-x64"
    ;;
  *)
    printf 'Unsupported macOS architecture: %s\n' "$architecture" >&2
    exit 1
    ;;
esac
app_dir="$output_dir/Flectar Mail.app"
archive_path="$output_dir/flectar-mail-macos-$asset_architecture"

if [[ ! -x "$binary_path" ]]; then
  printf 'Missing release binary: %s\n' "$binary_path" >&2
  exit 1
fi
if [[ -n "$look_library" && ! -f "$look_library" ]]; then
  printf 'Missing library of the Apple-style look: %s\n' "$look_library" >&2
  exit 1
fi
# One kind of Mac may build for the other, and Rosetta would run an Intel app
# on Apple silicon without a word.
for built in "$binary_path" ${look_library:+"$look_library"}; do
  built_architecture="$(lipo -archs "$built")"
  if [[ "$built_architecture" != "$mach_architecture" ]]; then
    printf '%s is built for %s, not %s.\n' "$built" "$built_architecture" "$mach_architecture" >&2
    exit 1
  fi
done

rm -rf "$app_dir"
mkdir -p \
  "$app_dir/Contents/MacOS" \
  "$app_dir/Contents/Frameworks" \
  "$app_dir/Contents/Library/LaunchAgents" \
  "$app_dir/Contents/Resources/Licenses/Flectar Mail" \
  "$app_dir/Contents/Resources/Licenses/Google Sans Flex" \
  "$app_dir/Contents/Resources/Licenses/Noto Emoji" \
  "$app_dir/Contents/Resources/Licenses/PDFium"
cp "$binary_path" "$app_dir/Contents/MacOS/flectar-mail"
# Registered with Login Items through SMAppService for "Start automatically".
# The second one is the agent's former name, which the app moves away from.
for agent in com.flectar.mail.start com.flectar.mail.login; do
  cp "$project_dir/platform/macos/$agent.plist" "$app_dir/Contents/Library/LaunchAgents/$agent.plist"
  plutil -lint "$app_dir/Contents/Library/LaunchAgents/$agent.plist"
done

python3 "$project_dir/scripts/stage-pdfium.py" \
  "$pdfium_target" "$app_dir/Contents/Frameworks" \
  --licenses-destination "$app_dir/Contents/Resources/Licenses/PDFium"
chmod 0755 "$app_dir/Contents/Frameworks/libpdfium.dylib"
packaged_look="$app_dir/Contents/Frameworks/libflectar-mail-look.dylib"
if [[ -n "$look_library" ]]; then
  cp "$look_library" "$packaged_look"
  chmod 0755 "$packaged_look"
  # A library is named by the path it was built at unless its build names it
  # by its place in the app, as the macOS job's does.
  look_name='@executable_path/../Frameworks/libflectar-mail-look.dylib'
  if [[ "$(otool -D "$packaged_look" | tail -n 1)" != "$look_name" ]]; then
    printf 'The library of the Apple-style look is not named %s:\n' "$look_name" >&2
    otool -D "$packaged_look" >&2
    exit 1
  fi
fi

# Every size follows Apple's macOS icon grid (resources/app-icon/generate.py),
# so the Dock shows the icon at the size of other apps' icons.
iconutil -c icns "$project_dir/resources/app-icon/flectar-mail.iconset" \
  -o "$app_dir/Contents/Resources/FlectarMail.icns"

cp "$project_dir/LICENSE" "$app_dir/Contents/Resources/Licenses/Flectar Mail/LICENSE"
cp -R "$project_dir/LICENSES" "$app_dir/Contents/Resources/Licenses/Flectar Mail/LICENSES"
cp "$project_dir/THIRD_PARTY_NOTICES.md" \
  "$app_dir/Contents/Resources/Licenses/Flectar Mail/THIRD_PARTY_NOTICES.md"
cp "$project_dir/resources/fonts/google-sans-flex/OFL.txt" \
  "$app_dir/Contents/Resources/Licenses/Google Sans Flex/OFL.txt"
cp "$project_dir/resources/fonts/google-sans-flex/README.md" \
  "$app_dir/Contents/Resources/Licenses/Google Sans Flex/README.md"
cp "$project_dir/resources/fonts/noto-emoji/OFL.txt" \
  "$app_dir/Contents/Resources/Licenses/Noto Emoji/OFL.txt"
cp "$project_dir/resources/fonts/noto-emoji/README.md" \
  "$app_dir/Contents/Resources/Licenses/Noto Emoji/README.md"

version="$(sed -n 's/^version = "\([^"]*\)"/\1/p' "$project_dir/Cargo.toml" | head -1)"
native_version="${version%%-*}"
sed \
  -e "s/@VERSION@/$native_version/g" \
  "$project_dir/platform/macos/Info.plist.in" > "$app_dir/Contents/Info.plist"

# Sign nested code before the containing app. These ad-hoc signatures are for
# builds without Apple credentials; sign-macos-release.sh replaces them with
# the Developer ID and notarizes the app when the credentials exist.
codesign --force --sign - "$app_dir/Contents/Frameworks/libpdfium.dylib"
if [[ -n "$look_library" ]]; then
  codesign --force --sign - "$packaged_look"
fi
# The hardened runtime ignores DYLD_ variables, so other programs can't load
# code into the app to read its keychain items. Its library validation would
# refuse the libraries the app loads with dlopen(), PDFium in the PDF worker
# (src/pdf_preview.rs) and the Apple-style look (src/system_look.rs), because
# ad-hoc signatures have no Team ID, so the entitlements turn that one check
# off. The Developer ID signing leaves them out: one team signs everything
# there, which library validation accepts. With library validation off,
# Gatekeeper rejects any library or rpath load command that points outside
# the app and the system.
entitlements="$project_dir/platform/macos/flectar-mail.entitlements"
plutil -lint "$entitlements"
codesign --force --options runtime --entitlements "$entitlements" --sign - "$app_dir"
signature="$(codesign --display --verbose=2 "$app_dir" 2>&1)"
runtime_flag='flags=0x[0-9a-f]+\([a-z,-]*runtime'
if [[ ! "$signature" =~ $runtime_flag ]]; then
  printf 'The app is not signed with the hardened runtime:\n%s\n' "$signature" >&2
  exit 1
fi
# An Intel Mac can package the Apple silicon app but not run it. The
# macos-release-check job of native-platforms.yml runs the same tests on Apple
# silicon. `uname -m` also says x86_64 in a shell under Rosetta, so ask the
# system what the Mac is. Only an Apple silicon one answers 1.
tested=true
if [[ "$mach_architecture" == arm64 && "$(sysctl -n hw.optional.arm64 2>/dev/null)" != 1 ]]; then
  tested=false
else
  # The PDF preview test runs the signed app, so it also shows that the
  # hardened runtime still lets the worker load PDFium.
  python3 "$project_dir/scripts/test-pdf-preview.py" "$app_dir/Contents/MacOS/flectar-mail"
  if [[ -n "$look_library" ]]; then
    # Each look starts from its own code, and the hardened runtime lets the
    # program load the library.
    python3 "$project_dir/scripts/test-macos-look.py" "$app_dir"
    # A start in the look that doesn't finish goes back to Flectar Mail's own.
    python3 "$project_dir/scripts/test-look-start-guard.py" "$app_dir"
  fi
fi

mkdir -p "$output_dir"
ditto -c -k --sequesterRsrc --keepParent "$app_dir" "$archive_path.zip"
printf 'Built %s\n' "$archive_path.zip"

bash "$project_dir/scripts/macos-disk-image.sh" "$app_dir" "$archive_path.dmg"
codesign --verify --deep --strict "$app_dir"
printf 'Built %s\n' "$archive_path.dmg"
if [[ "$tested" == false ]]; then
  printf 'NOT TESTED: this Mac cannot run the %s app. Test it on Apple silicon.\n' "$mach_architecture"
fi
