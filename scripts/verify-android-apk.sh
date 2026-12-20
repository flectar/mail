#!/usr/bin/env bash
set -euo pipefail

project_dir="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
apk="${1:-$project_dir/target/android/release/apk/flectar-mail.apk}"
signing_mode="${2:-test}"
android_sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"

if [[ ! -f "$apk" ]]; then
  printf 'APK not found: %s\n' "$apk" >&2
  exit 1
fi
if [[ -z "$android_sdk" || ! -d "$android_sdk/build-tools" ]]; then
  printf 'Android SDK build-tools not found. Set ANDROID_HOME.\n' >&2
  exit 1
fi

build_tools="$(find "$android_sdk/build-tools" -mindepth 1 -maxdepth 1 -type d -print | sort -V | tail -n 1)"
aapt="$build_tools/aapt"
apksigner="$build_tools/apksigner"
if [[ ! -x "$aapt" || ! -x "$apksigner" ]]; then
  printf 'aapt/apksigner not found under %s\n' "$build_tools" >&2
  exit 1
fi

badging="$($aapt dump badging "$apk")"
xmltree="$($aapt dump xmltree "$apk" AndroidManifest.xml)"

assert_contains() {
  local haystack="$1"
  local needle="$2"
  local description="$3"
  if [[ "$haystack" != *"$needle"* ]]; then
    printf 'APK verification failed: %s (missing %s)\n' "$description" "$needle" >&2
    exit 1
  fi
}

assert_contains "$badging" "package: name='com.flectar.mail'" 'package identity'
if [[ -n "${FLECTAR_ANDROID_VERSION_NAME:-}" ]]; then
  assert_contains "$badging" "versionName='$FLECTAR_ANDROID_VERSION_NAME'" 'release version name'
fi
if [[ "$signing_mode" == production && -n "${FLECTAR_ANDROID_VERSION_NAME:-}" ]]; then
  expected_code="$(python3 "$project_dir/scripts/android-version-code.py" "$FLECTAR_ANDROID_VERSION_NAME")"
  assert_contains "$badging" "versionCode='$expected_code'" 'shared release version code'
elif [[ -n "${FLECTAR_ANDROID_VERSION_CODE:-}" ]]; then
  assert_contains "$badging" "versionCode='$FLECTAR_ANDROID_VERSION_CODE'" 'release version code'
fi
assert_contains "$badging" "sdkVersion:'26'" 'minimum SDK'
assert_contains "$badging" "targetSdkVersion:'36'" 'target SDK'
assert_contains "$badging" "uses-permission: name='android.permission.INTERNET'" 'network permission'
assert_contains "$badging" "uses-permission: name='android.permission.ACCESS_NETWORK_STATE'" 'network-state permission'
assert_contains "$badging" "uses-permission: name='android.permission.POST_NOTIFICATIONS'" 'notification permission declaration'
assert_contains "$badging" "uses-permission: name='android.permission.RECEIVE_BOOT_COMPLETED'" 'persisted mail check permission'
assert_contains "$badging" "uses-permission: name='android.permission.USE_EXACT_ALARM'" 'exact reminder alarm permission'
assert_contains "$badging" "uses-permission: name='android.permission.SCHEDULE_EXACT_ALARM' maxSdkVersion='32'" 'exact reminder alarm permission before Android 13'
assert_contains "$badging" "native-code: 'arm64-v8a'" 'arm64 ABI'
assert_contains "$badging" 'application-icon-' 'launcher icon'
# Release builds may shorten resource paths, so find the network security
# config through the resource table.
security_config_entry="$($aapt dump --values resources "$apk" | awk '
  / com\.flectar\.mail:xml\/network_security_config: t=/ { id = $2; next }
  id != "" && /\(string8\) "/ { sub(/.*\(string8\) "/, ""); sub(/".*/, ""); print id, $0; exit }')"
security_config_id="${security_config_entry%% *}"
security_config_path="${security_config_entry#* }"
if [[ -z "$security_config_entry" ]]; then
  printf 'APK verification failed: network security config resource is missing\n' >&2
  exit 1
fi
assert_contains "$xmltree" "android:networkSecurityConfig(0x01010527)=@$security_config_id" 'network security config'
security_config="$($aapt dump xmltree "$apk" "$security_config_path")"
assert_contains "$security_config" 'cleartextTrafficPermitted=(type 0x12)0x0' 'cleartext traffic disabled'
assert_contains "$security_config" 'src="system"' 'system certificate authorities trusted'
assert_contains "$security_config" 'src="user"' 'user-added certificate authorities trusted'
assert_contains "$xmltree" 'android:scheme(0x01010027)="msauth"' 'Microsoft OAuth callback scheme'
assert_contains "$xmltree" 'android:host(0x01010028)="com.flectar.mail"' 'Microsoft OAuth callback host'
assert_contains "$xmltree" 'android:exported(0x01010010)=(type 0x12)0xffffffff' 'explicitly exported callback/launcher Activity'
assert_contains "$xmltree" 'com.flectar.mail.FlectarActivity' 'Google AuthorizationClient Activity host'
assert_contains "$xmltree" 'com.flectar.mail.NotificationActionReceiver' 'notification button receiver'
assert_contains "$xmltree" 'com.flectar.mail.ReminderReceiver' 'reminder alarm receiver'
assert_contains "$xmltree" 'android.intent.action.BOOT_COMPLETED' 'reminder alarm set again after a restart'
assert_contains "$xmltree" 'com.flectar.mail.JoinActivity' 'reminder Join activity'
assert_contains "$xmltree" 'com.flectar.mail.MailCheckJob' 'background mail check job'
assert_contains "$xmltree" 'android.permission.BIND_JOB_SERVICE' 'mail check job binding permission'
assert_contains "$xmltree" 'android:allowBackup(0x01010280)=(type 0x12)0x0' 'Android backup disabled'
# On Android 12 and later, allowBackup="false" doesn't stop device-to-device
# transfer on some devices. The data extraction rules keep everything out of
# both cloud backup and device transfer.
rules_entry="$($aapt dump --values resources "$apk" | awk '
  / com\.flectar\.mail:xml\/data_extraction_rules: t=/ { id = $2; next }
  id != "" && /\(string8\) "/ { sub(/.*\(string8\) "/, ""); sub(/".*/, ""); print id, $0; exit }')"
if [[ -z "$rules_entry" ]]; then
  printf 'APK verification failed: data extraction rules resource is missing\n' >&2
  exit 1
fi
assert_contains "$xmltree" "android:dataExtractionRules(0x0101063e)=@${rules_entry%% *}" 'data extraction rules referenced'
rules="$($aapt dump xmltree "$apk" "${rules_entry#* }")"
if [[ "$rules" == *'E: include'* ]]; then
  printf 'APK verification failed: data extraction rules include app data\n' >&2
  exit 1
fi
# A section without excludes backs up everything, so each one must exclude
# every storage root.
for section in cloud-backup device-transfer; do
  body="$(awk -v s="E: $section" '
    index($0, s) { on = 1; depth = match($0, /[^ ]/); next }
    on && /E: / && match($0, /[^ ]/) <= depth { exit }
    on { print }' <<<"$rules")"
  assert_contains "$body" 'E: exclude' "$section rules"
  for domain in root device_root external; do
    assert_contains "$body" "domain=\"$domain\"" "$section excludes $domain"
  done
done

if [[ "$badging" == *"application-debuggable"* ]]; then
  printf 'APK verification failed: release application is debuggable\n' >&2
  exit 1
fi
if [[ "$badging" == *"'x86'"* || "$badging" == *"'x86_64'"* ]]; then
  printf 'APK verification failed: release artifact contains an emulator ABI\n' >&2
  exit 1
fi
archive_listing="$(unzip -l "$apk")"
if [[ "$archive_listing" != *'classes.dex'* ]]; then
  printf 'APK verification failed: Google Play Services bridge classes are absent\n' >&2
  exit 1
fi

python3 "$project_dir/scripts/verify-android-native.py" "$apk"

signing="$($apksigner verify --verbose --print-certs "$apk")"
printf '%s\n' "$signing"
signing_args=("$signing_mode")
if [[ "$signing_mode" == production || "${CI:-}" == true || "${GITHUB_ACTIONS:-}" == true ]]; then
  # Published previews and stable releases must match the same committed
  # certificate. Verification needs no access to the private key or password.
  # Google Play builds are signed with the upload key, which has its own pin.
  case "${FLECTAR_ANDROID_SIGNING_KEY:-app}" in
    app) pin=app-signing-certificate.sha256 ;;
    upload) pin=play-upload-certificate.sha256 ;;
    *)
      printf 'Unknown Android signing key: %s\n' "$FLECTAR_ANDROID_SIGNING_KEY" >&2
      exit 1
      ;;
  esac
  expected_sha256="$(cat "$project_dir/platform/android/$pin")"
elif [[ "$signing_mode" == test ]]; then
  data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
  keystore="${FLECTAR_ANDROID_TEST_KEYSTORE:-$data_home/flectar-mail/android/test-signing.keystore}"
  if [[ ! -f "$keystore" ]]; then
    printf 'Expected test keystore not found: %s\n' "$keystore" >&2
    exit 1
  fi
  # Local development keys are unrelated to the published app identity.
  expected_sha256="$(keytool -exportcert -keystore "$keystore" -alias androiddebugkey -storepass android | sha256sum)"
else
  printf 'Unknown Android signing mode: %s\n' "$signing_mode" >&2
  exit 1
fi
signing_args+=(--expected-sha256 "${expected_sha256%% *}")
printf '%s\n' "$signing" | python3 "$project_dir/scripts/verify-android-signing.py" "${signing_args[@]}"
printf 'Verified Android package metadata, arm64 ABI, TLS policy, and signing: %s\n' "$apk"
