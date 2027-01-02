# Android JNI regression checks

Issue [#64](https://github.com/flectar/mail/issues/64) reported an
`UnsatisfiedLinkError` when Java delivered a Google authorization result.
`NativeActivity` opens the native library and calls `ANativeActivity_onCreate`,
but this does not register the library with ART's Java native-method lookup.
Java must also load it with `System.loadLibrary` before any native callback
can run.

`FlectarApplication` does that as the process starts, for every class. The
package holds the app as two libraries, one for each look
(`docs/design-system.md`, The system's look in the downloads), and a process
must load only the one Settings chose, so no other class picks a library.
Each class that Android starts asks `FlectarApplication` for the app as it
loads (`loadIfNone`), which loads Flectar Mail's own look only in a process
that has none: one that Android started for a backup or a transfer to
another device, where it runs no `FlectarApplication`
([restricted backup mode](https://developer.android.com/identity/data/autobackup)).
`NativeActivity` loads `libflectar_mail_entry.so`, which passes the start on
to the library `FlectarApplication` loaded (`platform/android/entry.c`).

References:

- [Android JNI loading guidance](https://developer.android.com/ndk/guides/jni-tips#native_libraries)
- [NativeActivity library loading](https://android.googlesource.com/platform/frameworks/base/+/master/core/jni/android_app_NativeActivity.cpp)
- [ART native-method lookup](https://android.googlesource.com/platform/art/+/master/runtime/jni/java_vm_ext.cc)
- [Android instrumentation tests](https://developer.android.com/training/testing/instrumented-tests)

## Offline and packaged-library checks

```sh
python3 scripts/test-android-jni.py
python3 scripts/test-pdf-packaging.py
python3 scripts/verify-android-native.py path/to/flectar-mail.apk
```

The offline tests require a C compiler (`cc`) and GNU `readelf` or
`llvm-readelf`. Set `READELF` to an NDK `llvm-readelf` path if needed.
APK verification checks the dynamic symbol table for the native entry point
and every Java callback, in every packaged ABI, after release stripping. It
checks them in the library of each look, and that those two and
`libflectar_mail_entry.so` carry the names of their files as SONAME, which is
how the entry finds the loaded one.
Both Android release workflows already invoke this verifier through
`verify-android-apk.sh`. Symbol checks alone cannot verify Java library loading.

## Device JNI tests

Build and stage the release Rust library and PDFium with the normal test APK
script, then run the instrumentation suite on a connected ARM64 test device:

```sh
./scripts/build-android-test-apk.sh
./platform/android/gradle/gradlew -p platform/android/gradle \
  :app:connectedDebugAndroidTest
```

This installs a debug application and a separate test APK. Use a test device
or Android user profile without an existing Flectar installation signed by a
different key. The Rust library is still the stripped release library staged
by the build script. An emulator needs a matching native ABI staged under
`target/android/gradle-jni`, or a Google APIs image with ARM64 translation.
Both Android release workflows run these tests on the API 30 Google APIs x86_64
image, which supports ARM64 translation, and retain the instrumentation reports.
Pull requests that change the Android host or the Android-specific Rust code
those tests reach, and main every night, run them on the API 36 default x86_64
image with debug builds of the app's libraries for x86_64, made by the release
builds' own script (`.github/workflows/android-tests.yml`). API 36 is the app's target, so its
code for the newest systems runs there.

`NativeCallbacksTest` invokes all five native callbacks through the real
`FlectarActivity` class and packaged Rust library. It intentionally does not
load the library itself or launch the Activity. No Google account, network
access, OAuth registration, or mailbox data is needed. Removing the loads
from `FlectarApplication` and from `FlectarActivity` must make the invocation
tests fail with `UnsatisfiedLinkError`. These tests verify linkage, not OAuth
authorization semantics.

`LookLibrariesTest` checks which saved choices pick the Material look's
library, that the package holds both looks' libraries and the one that
starts them, and that the test's process has loaded only the library of the
saved look, as it started. It also checks that a start in the Material look
that left its guard behind takes the choice back to Flectar Mail's own look.
No test opens the app's window, so check the look itself on a device: choose
**Material** under Settings → General → Appearance → **Look**, close the app
with Back and open it again. To check the guard there, end the app within ten
seconds of opening it, with `adb shell am force-stop com.flectar.mail`. The
next start is in Flectar Mail's own look, and **Look** says why.

`LauncherIconsTest` switches the launcher entry through every app icon offered
in Settings and checks that exactly one entry stays visible, then restores the
default orange icon. The app switches entries only after it leaves the
foreground; check that by choosing an icon in Settings and returning to the
home screen.

`SpellingTest` checks spelling through `Spelling.java` with the device's own
spell checker: misspelled words and their UTF-16 places, a full stop at the
end, corrections, and a session started again. It needs a spell checker that
knows English, as Android's own keyboard does on the emulator's default images
(`target: default`). Gboard on the Google APIs images answers late and passes
every word, so the tests are skipped there, as on the release workflows'
emulator. They run on the pull request and nightly emulator, which uses the
default image.

## Email links and sharing

`IncomingTest` reads links and shared text and files from intents, without a
window. It checks that Android offers the app for them, that only `content://`
addresses of other apps are read, and that an intent opened again from the
list of recent apps is recognized. `SharedCopiesTest` copies files from a
provider in the test app, which fails, stops halfway or reports a false size.
On a device, check with an account set up:

1. Tap an email link in a browser, with Flectar Mail closed and with it open.
   Each time one new message opens with the link's address.
2. Share a text, a photo and several files from other apps. Check the names
   and sizes of the attachments.
3. Turn the phone, leave the app and come back from the list of recent apps.
   No second message opens.
4. Share while writing a message. It goes to Drafts, and what was shared opens.
5. Share while writing a signature or a template. It stays open and says that
   something waits, which opens once you close it.

From Android 15 on, Android itself refuses a file that the other app may not
read (`requireContentUriPermissionFromCaller`). That app gets a
`SecurityException` from `startActivity`, and Flectar Mail doesn't open:

```sh
adb shell am start -n com.flectar.mail/.FlectarActivity \
  -a android.intent.action.SEND -t text/plain \
  --eu android.intent.extra.STREAM content://com.android.contacts/contacts/1/photo
```

## Keyboard input

`InputConnectionTest` runs with `connectedDebugAndroidTest`. It drives
Slint's Java input view on the main thread and records the events it
would send to Rust. It covers both orders of a key and the end of
composition, nested batches, direct text commits and deletions, a word
marked for corrections, a connection restart in the same field, a
connection that Android asks for and drops, and switching to read-only
text.
`FormattedClipboardTest` copies formatted text and reads it back, and checks
that a picture's address is only followed into another app.
The host tests in `search_fields` and `composer_opening_focus` apply the
Android edits to Slint fields and the message editor.

For a device check, record the app version, phone, Android version,
keyboard and language. On Android 12 try Gboard, SwiftKey and Samsung
Keyboard where available, with suggestions enabled.

1. In Search and Subject, type `hello` and press the period before accepting
   a suggestion. Check for `hello.` after the suggestions change. Type
   `hello` again, press Backspace twice and check for `hel`.
2. In To, type `ann@example`, press the period, then Backspace. Check that
   the period appears at the end and only the period is deleted.
3. In a reply, type a word before the signature. Correct it in the middle
   of the line, then try a period, Backspace and Enter. Check the caret,
   undo and the saved draft. Repeat with accented text and an emoji.
4. Switch fields while a suggestion is open. Check that nothing from the
   first field appears in the second. Back should dismiss the keyboard once.
5. Long-press read-only text and check the handles, Copy and Select all.
   The keyboard should stay hidden and Cut and Paste should be absent.
6. With a mouse or a touchpad, double-click a word in Subject. Check that it
   stays selected, also when another field had the cursor before. Then drag
   from its end to the left and type a letter, which should replace just what
   is selected.
7. With the cursor in Subject, switch to another keyboard and type. The text
   should arrive.
8. In a message that is longer than the screen, tap a word. The round handle
   under the cursor should go after four seconds, or with the next letter, and a
   tap on it should open the menu. Tap again and scroll away. The handle should
   go with its line, and the keyboard should stay as it was. Hold a finger on a
   word until it is selected and type a letter, which should replace just that
   word. Try the same in an event's description.
9. Hold a finger on a word in a message and drag the handles at its ends over a
   few lines. Each should hang from the letter under the finger, and the menu
   should come back as the finger lifts. Try the same in Subject and in an
   event's description.
10. Do the same with a word in Arabic or Hebrew. Both handles should hang
    outside the marked text, the one at its start on the right.
11. On Android 9 or later, drag a handle once more. The letters it goes past
    should show above the finger until it lifts. With the round handle under the
    cursor, the cursor should show there too and not blink.
12. Tap Search. The keyboard should have a key for searching, which searches and
    puts the keyboard away. In To, and in a server's name under Settings, it
    should neither begin with a capital nor correct what is typed.
13. Copy some text with a link and bold letters from a web page. Hold a finger
    in a message until the menu shows and choose Paste. The link and the bold
    letters should be there. Paste as plain text should bring the letters alone,
    and the subject only takes those. Copy a picture in the browser and paste it
    into the message. Then copy a few formatted words from the message into
    another app that keeps formatting, and a list from a message you received.

## What a finger feels

An emulator can't be felt, so this takes a phone. Hold a message in the list, an
account in the sidebar and the sender's address in an open message. Each should
answer with a short vibration, after the time chosen under **Touch & hold delay**
in Android's accessibility settings. Hold a word in Search, which has no cursor
yet. The word should be marked and felt while the finger still rests, and the
keyboard should come as it lifts. Swipe a message aside and pull the list down
from its top. You should feel it once as letting go would act, and once more if
the finger goes back. With **Touch feedback** turned off in Android's settings
nothing vibrates.

## Sign-in acceptance check

On the reported Pixel/GrapheneOS configuration and a supported stock Android
device, use an APK whose signing certificate and package are registered for
Google authorization. Exercise successful sign-in, consent cancellation,
and an authorization failure. Check that a result reaches the app without
`UnsatisfiedLinkError`; cancellation/failure must leave the app usable.
Also background/resume the app and open/cancel the document picker, since
those callbacks use the same library-loading path.

Record the APK version, Android version and test results before closing #64.
If Google authorization still fails, preserve the provider's error separately
from JNI linkage failures; never include access tokens or mailbox data in logs.

## Reading the log

`adb logcat -s flectar-mail` shows the app's log. A debug build writes the
app's own messages in full. For those of a library, add it to `OWN_CRATES` in
`src/app_log.rs`.

## OAuth configuration and issue #65

Preview builds may omit either `FLECTAR_GOOGLE_ANDROID_CLIENT_ID` or
`FLECTAR_MICROSOFT_ANDROID_CLIENT_ID`. No placeholder is substituted. Without
the Microsoft ID, Outlook stays unavailable until a valid custom registration
is saved through Sign-in settings. A supplied invalid ID fails the build before
compilation. Production builds require the Microsoft ID and verify that the
configured Microsoft redirect matches the APK signing certificate.

Google sign-in never sends a client ID. Play services finds the Google Cloud
project from the package and the signing certificate, and Google lets only one
project register each such pair. A copy signed with the pinned release key
offers Gmail sign-in only when the build bundles
`FLECTAR_GOOGLE_ANDROID_CLIENT_ID`, which says that Flectar Mail's project is
ready for it, so production builds may leave it out. A copy signed with any
other key offers it always, and Sign-in settings show the package name and
the key's SHA-1 to register in the signer's own project. Tokens already granted
keep refreshing either way; only new consent is refused. To test both, install
the release APK, then the same APK re-signed with a test key
(`apksigner sign --ks <test keystore> --out resigned.apk <apk>`, after
uninstalling the first).

Microsoft client IDs must be the nonzero Application (client) ID from Entra app
registration, in hyphenated GUID form. The app validates bundled, custom and
runtime configuration before starting authorization. Existing invalid saved
IDs remain editable, and unrelated settings remain usable. Invalid custom
input is rejected without changing either provider's saved registration.

For working Outlook sign-in, register the Android package `com.flectar.mail`
and the signing certificate of the APK being installed. Obtain the certificate
hash and exact redirect with `scripts/android-signing-identities.sh <apk>`.
The running app derives its redirect from its installed signing certificate;
setting a build variable alone does not register that redirect with Microsoft.
The app uses the `common` authority for work/school and personal Microsoft
accounts, so choose the corresponding supported account types in Entra. This
is a public client using authorization code with PKCE; do not add a client secret.

References: [Microsoft app registration](https://learn.microsoft.com/en-us/entra/identity-platform/quickstart-register-app),
[Android client configuration](https://learn.microsoft.com/en-us/entra/msal/android/msal-configuration),
and [Android signing redirects](https://learn.microsoft.com/en-us/entra/msal/android/frequently-asked-questions).

Run `python3 scripts/test-android-oauth.py` for the build configuration regression
tests. Run `cargo test -p flectar-mail-core --locked --test oauth_settings` for
saved configuration, atomic rejection, and the no-browser-on-invalid-ID check.
Local syntax validation cannot establish that an ID is registered, that its
redirect is registered, or that a tenant permits consent. Check real sign-in
using the release registration and signing certificate before promising
built-in Outlook availability.
