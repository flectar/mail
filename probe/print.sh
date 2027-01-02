#!/bin/bash
# The app that other machines built, put together as Xcode does it, on an iPhone and an iPad in the simulator, with
# the tests of Print.swift. PARTS chooses among "again", "normal" and "pad".
set -u
here="$(cd "$(dirname "$0")" && pwd)"; root="$PWD"; out="$root/out"; mkdir -p "$out"; chmod 777 "$out"
newest() {
  type=$(xcrun simctl list devicetypes | sed -nE "s/.*\((com\.apple\.CoreSimulator\.SimDeviceType\.$1)\)\$/\1/p" | tail -1)
  runtime=$(xcrun simctl list runtimes -j | TYPE="$type" python3 -I -c 'import json,os,sys; r=[x for x in json.load(sys.stdin)["runtimes"] if x["isAvailable"] and x["name"].startswith("iOS") and any(d["identifier"]==os.environ["TYPE"] for d in x["supportedDeviceTypes"])]; r.sort(key=lambda x:[int(n) for n in x["version"].split(".")]); print(r[-1]["identifier"] if r else "")')
  [ -n "$type" ] && [ -n "$runtime" ]
}
devices=()
for wanted in 'normal:iPhone-1[67]' 'pad:iPad-Pro-13-inch[^)]*'; do
  name="${wanted%%:*}"; case " ${PARTS:-again normal pad} " in *" $name "* | *" again "*) ;; *) continue ;; esac
  [ "$name" = pad ] && case " ${PARTS:-again normal pad} " in *" pad "*) ;; *) continue ;; esac
  newest "${wanted#*:}" || { echo "no device for $wanted"; continue; }
  mkdir -p "$out/$name"; chmod 777 "$out/$name"; echo "$runtime $type $(uname -m) $(xcodebuild -version | head -1)" | tee "$out/$name/machine.txt"
  devices+=("$name:$(xcrun simctl create "$name" "$type" "$runtime")")
done
[ "${#devices[@]}" -gt 0 ] || exit 1
first="${devices[0]#*:}"; xcrun simctl boot "$first" &
archive="$RUNNER_TEMP/xcodegen.zip"
curl --fail --location --silent --show-error --retry 6 --retry-all-errors https://github.com/yonaskolb/XcodeGen/releases/download/2.46.0/xcodegen.zip --output "$archive" || exit 1
echo "4d9e34b62172d645eed6457cac13fc222569974098ef4ee9c3368bedf0196806  $archive" | shasum -a 256 --check || exit 1
unzip -q "$archive" -d "$RUNNER_TEMP"; generate="$RUNNER_TEMP/xcodegen/bin/xcodegen"
swiftc -O -swift-version 5 -suppress-warnings "$here/ocr.swift" -o "$RUNNER_TEMP/ocr" || exit 1
export OCR_WAY="$RUNNER_TEMP/ocr-way"
"$RUNNER_TEMP/ocr" --test > "$out/ocr-test.txt" 2>&1 || {
  HOMEBREW_NO_AUTO_UPDATE=1 brew install --quiet tesseract > /dev/null 2>&1
  "$RUNNER_TEMP/ocr" --test > "$out/ocr-test.txt" 2>&1 || { cat "$out/ocr-test.txt"; exit 1; }
}
# PrintMessage.m as it is, and as it was before its last change.
mkdir -p "$here/now" "$here/before"; cp platform/ios/PrintMessage.m "$here/now/"
grep -vF -e 'if (current) return;' -e '// Presenting again would' platform/ios/PrintMessage.m > "$here/before/PrintMessage.m"
diff "$here/before/PrintMessage.m" "$here/now/PrintMessage.m"
cd "$here" && "$generate" generate --quiet || exit 1
xcodebuild build-for-testing -quiet -project Print.xcodeproj -scheme Print -destination "id=$first" -derivedDataPath "$RUNNER_TEMP/dd" 2>&1 | tail -20
cd "$root"
app=""
if [ -f built/program.tar ]; then
  for part in program look; do tar -C built -xf "built/$part.tar"; done
  # Stands in for cargo, which platform/ios/build-with-cargo.sh looks for in rustup's folder first.
  mkdir -p "$HOME/.cargo/bin"; rm -f "$HOME/.cargo/bin/cargo"
  cat > "$HOME/.cargo/bin/cargo" <<STUB
#!/bin/bash
mkdir -p "\$CARGO_TARGET_DIR/aarch64-apple-ios-sim/debug"
exec cp "$root/built/flectar-mail" "\$CARGO_TARGET_DIR/aarch64-apple-ios-sim/debug/flectar-mail"
STUB
  chmod 755 "$HOME/.cargo/bin/cargo"
  version=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -1)
  "$generate" generate --quiet --spec platform/ios/project.yml || exit 1
  xcodebuild build -quiet -project platform/ios/FlectarMail.xcodeproj -scheme FlectarMail -configuration Debug \
    -destination "id=$first" -derivedDataPath "$RUNNER_TEMP/app" ENABLE_DEBUG_DYLIB=NO CODE_SIGN_IDENTITY=- \
    MARKETING_VERSION="${version%%-*}" CURRENT_PROJECT_VERSION="$(python3 scripts/android-version-code.py "$version")" 2>&1 | tail -40
  app="$RUNNER_TEMP/app/Build/Products/Debug-iphonesimulator/FlectarMail.app"
  [ -f "$app/FlectarMail" ] || { echo "no app"; exit 1; }
  rm -rf "$app/Frameworks/FlectarMailLook.framework"; cp -R built/FlectarMailLook.framework "$app/Frameworks/"
  codesign --force --sign - "$app/Frameworks/FlectarMailLook.framework" && codesign --force --sign - "$app" && codesign --verify --deep --strict "$app" || exit 1
fi
mkdir -p "$root/seeds"; gzip -dc "$here/print.db.gz" > "$root/seeds/print.db"; chmod -R a+rwX "$root/seeds"

answer() { # answer DEVICE OUT
  local asked name text nth picture
  while sleep 0.2; do
    for asked in "$2"/ask-*; do
      [ -f "$asked" ] || continue
      name="${asked##*/ask-}"; rm "$asked"
      xcrun simctl ui "$1" "${name%-*}" "${name##*-}" >> "$2/settings.txt" 2>&1; touch "$2/done"
    done
    if [ -f "$2/find" ]; then
      { read -r text; read -r nth; read -r picture; read -r asked; } < "$2/find"; rm "$2/find"
      "$RUNNER_TEMP/ocr" "$2/$picture.png" "$text" "$nth" > "$2/found.part" 2>> "$2/ocr.txt"
      mv "$2/found.part" "$2/found-$asked"
    fi
  done
}
# What the app's process has in memory, each second, in MB.
memory() { while sleep 1; do ps -axo rss=,comm= | awk -v t="$(date +%H:%M:%S)" '/FlectarMail.app\/FlectarMail$/ { print t, int($1 / 1024) }' >> "$1/memory.txt"; done; }
run() { xcodebuild test-without-building -quiet -project "$here/Print.xcodeproj" -scheme Print -destination "id=$1" -derivedDataPath "$RUNNER_TEMP/dd" -only-testing:"PrintTests/$2" 2>&1 | tail -40; }
for one in "${devices[@]}"; do
  name="${one%%:*}"; device="${one#*:}"
  [ "$device" = "$first" ] || xcrun simctl boot "$device"
  xcrun simctl bootstatus "$device" -b | tail -1
  export TEST_RUNNER_OUT="$out/$name" TEST_RUNNER_SEEDS="$root/seeds" TEST_RUNNER_DATA=""
  xcrun simctl spawn "$device" log stream --level default --predicate 'eventMessage CONTAINS "Flectar Mail"' > "$out/$name/system.txt" 2>&1 & logs=$!
  answer "$device" "$out/$name" & answers=$!
  memory "$out/$name" & watched=$!
  if [ "$name" = normal ]; then case " ${PARTS:-again normal pad} " in *" again "*)
    for small in Now Before; do xcrun simctl install "$device" "$RUNNER_TEMP/dd/Build/Products/Debug-iphonesimulator/$small.app"; done
    run "$device" AgainTests ;;
  esac; fi
  case " ${PARTS:-again normal pad} " in *" $name "*)
    if [ -n "$app" ] && xcrun simctl install "$device" "$app"; then
      TEST_RUNNER_DATA=$(xcrun simctl get_app_container "$device" com.flectar.mail data); export TEST_RUNNER_DATA
      if [ "$name" = pad ]; then run "$device" PadPrintTests; else run "$device" PhonePrintTests; fi
    fi ;;
  esac
  kill "$answers" "$logs" "$watched"; xcrun simctl shutdown "$device"
  rm -f "$out/$name"/{done,find,finding.png,found.part,found-*}
  echo "=== $name"; cat "$out/$name/log.txt"
done
cp ~/Library/Logs/DiagnosticReports/*.ips "$out/" 2>/dev/null
ls -la "$out"/*
