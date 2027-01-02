# Testing the OpenHarmony port

This is the local device checklist beside CI. CI builds with `SKIP_SIGN=1` and
never receives signing material; signed packages are tested on a real device
with the material below.

## API floor and test builds

The packaged manifest targets HarmonyOS 6.1.0(23) by default (`60100023`).
Test a device on API 22 (HarmonyOS 6.0) without changing tracked files:

```sh
OHOS_MIN_API=60000022 \
OHOS_OMIT_PASTEBOARD=1 \
SCAN_KIT=openharmony APP=mail PROFILE=release CARGO_BUILD_JOBS=4 \
    sh platform/ohos/scripts/build-hap.sh
```

- `OHOS_MIN_API` only overrides the manifest min/target API. An API 22 build
  is a test build; production packages keep the default API 23 floor.
- `OHOS_OMIT_PASTEBOARD=1` drops `ohos.permission.READ_PASTEBOARD` from a test
  build signed with a debug profile that does not list it in
  `acls.allowed-acls`. Without that ACL the installer rejects the package
  (`grant request permissions failed`). A `RELEASE_SIGN=1` build refuses to
  omit it.
- `SKIP_RUST=1` reuses the existing cdylib for an ArkTS-only compile check;
  never install such a package.

## Profile checks

`platform/ohos/scripts/profile-info.py` prints the bundle, type, expiry, ACLs
and app-privilege capabilities of a signed `.p7b` profile and can fail early
when a required grant is absent:

```sh
python3 platform/ohos/scripts/profile-info.py PROFILE.p7b --require-pasteboard
python3 platform/ohos/scripts/profile-info.py PROFILE.p7b --require-reminders
```

`build-hap.sh` performs the same profile checks before compiling. For a
release profile missing `ohos.permission.READ_PASTEBOARD` it stops with an
error; for a debug test profile it warns (or omits it with
`OHOS_OMIT_PASTEBOARD=1`). A manifest that declares agent reminders also needs
`reminder_capability`, which a local debug profile cannot supply.

## Device smoke

With a device connected (USB target or `HDC_TARGET` from `env.sh`):

```sh
HDC_TARGET=<device-target> BUNDLE=com.flectar.mail \
    sh platform/ohos/scripts/device-smoke.sh path/to/signed.hap
```

The script checks the device API, installs the HAP when given, verifies the
manifest lists `EntryAbility` and `WorkSchedulerAbility`, launches the app and
confirms its process started. It does not drive UI interactions; use the
checklist below for those.

## Manual checklist for the parity changes

- **Back**: in Settings → Sync → Add a device, and in the composer, press the
  system Back gesture/key. A menu/dialog closes first, then the page steps
  back; Back on the top-level list leaves the app. On the consent screen Back
  may leave immediately (no Slint window is loaded yet).
- **Share target**: from another app share plain text and a picture/file to
  Flectar Mail. The app opens a new message with the text in the body and the
  files attached/copied from the app cache; sharing while the app is running
  does the same without relaunching.
- **Network changes**: while the app is in front, turn Wi-Fi off/on or switch
  networks. Logs/UI should report the network state and accounts should retry
  without waiting for the next manual check; Settings → Network keeps the
  metered indicator.
- **Notification action**: with the app process ended, press an action button
  (mark read/archive/trash) on a new-mail notification. The action should be
  saved without loading the mail window; opening the app should show it applied
  or queued. Tapping the notification itself still opens the conversation.
- **Clipboard ACL**: with a profile that grants `READ_PASTEBOARD`, copy text or
  a picture in another app and paste into a composer/field. With a profile
  without the ACL, use `OHOS_OMIT_PASTEBOARD=1` only for unrelated tests.
- **Accessibility**: the XComponent registers its native ArkUI accessibility
  provider (API 13+) and exposes Slint's accessible tree, including
  copy/paste/cut actions on text inputs and live-region announcements. Enable
  the system screen reader and verify labels, roles, bounds, focus movement,
  activation, text-field editing and status announcements; `uitest dumpLayout`
  should list the Slint `text`/`button`/`select`/container nodes and triggers
  the provider query without opening the screen reader. Check reduce-motion
  (API 23+) and touch targets manually.
