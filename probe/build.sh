#!/usr/bin/env bash
# build.sh <mail> <apks> <probe> : the release package without and with the change, with the same native libraries. The key is made here and ends with the machine.
set -uo pipefail
mail="$1"; apks="$2"; probe="$3"; mkdir -p "$apks" "$apks/../reports"; reports="$(cd "$apks/../reports" && pwd)"
password="$(openssl rand -hex 16)"; key="$RUNNER_TEMP/probe.keystore"
keytool -genkeypair -keystore "$key" -storepass "$password" -keypass "$password" -alias probe -keyalg RSA -keysize 2048 -validity 7 -dname "CN=Throwaway probe" 2> /dev/null
export FLECTAR_ANDROID_KEYSTORE="$key" FLECTAR_ANDROID_KEYSTORE_PASSWORD="$password" FLECTAR_ANDROID_KEY_ALIAS=probe FLECTAR_ANDROID_KEY_PASSWORD="$password"
outputs="$mail/target/android/gradle/app/outputs"; script="$mail/platform/android/gradle/app/build.gradle.kts"
package() {
  rm -rf "$outputs/apk/release" "$outputs/bundle/release"
  "$mail/platform/android/gradle/gradlew" --no-daemon -p "$mail/platform/android/gradle" :app:assembleRelease :app:bundleRelease > "$reports/$1.log" 2>&1 || { tail -40 "$reports/$1.log"; exit 1; }
  cp "$outputs/apk/release/app-release.apk" "$apks/$1.apk"; cp "$outputs/bundle/release/app-release.aab" "$reports/$1.aab"
}
package b
[ "$(grep -c 'isMinifyEnabled = true' "$script")" = 1 ] || exit 1
sed -i 's/isMinifyEnabled = true/isMinifyEnabled = false/' "$script"; package a
rm -f "$key"; python3 "$probe/sizes.py" "$apks" "$reports" | tee "$reports/sizes.txt"; rm -f "$reports"/*.aab
