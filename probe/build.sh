#!/usr/bin/env bash
# build.sh <mail> <apks> <probe> : the release, the package the tests run on, and a debug one, with the same native libraries.
set -uo pipefail
mail="$1"; apks="$2"; probe="$3"; mkdir -p "$apks" reports
password="$(openssl rand -hex 16)"; key="$RUNNER_TEMP/probe.keystore"
keytool -genkeypair -keystore "$key" -storepass "$password" -keypass "$password" -alias probe -keyalg RSA -keysize 2048 -validity 7 -dname "CN=Throwaway probe" 2> /dev/null
g() { local from=$SECONDS; "$mail/platform/android/gradle/gradlew" --no-daemon -p "$mail/platform/android/gradle" "$@" > reports/gradle.log 2>&1 || { grep -E "Missing class|ERROR|error:|rong|referenced from" reports/gradle.log | head -60; tail -60 reports/gradle.log; exit 1; }; echo "== $* took $((SECONDS - from)) s"; grep -E "^WARNING|^w: |warning:" reports/gradle.log | sort -u | head; true; }
o="$mail/target/android/gradle/app/outputs"
( export FLECTAR_ANDROID_KEYSTORE="$key" FLECTAR_ANDROID_KEYSTORE_PASSWORD="$password" FLECTAR_ANDROID_KEY_ALIAS=probe FLECTAR_ANDROID_KEY_PASSWORD="$password"; g :app:assembleRelease :app:bundleRelease ) || exit 1
rm "$key"; cp "$o/apk/release/app-release.apk" "$apks/release.apk"; cp "$o/bundle/release/app-release.aab" reports/release.aab; for f in mapping usage configuration; do gzip -c "$o/mapping/release/$f.txt" > "reports/release-$f.txt.gz"; done
g :app:compileShrunkAndroidTestJavaWithJavac :app:lintDebug
g :app:assembleShrunk :app:assembleShrunkAndroidTest
cp "$(find "$o/apk/shrunk" -name '*.apk')" "$apks/shrunk.apk"; cp "$(find "$o/apk/androidTest/shrunk" -name '*.apk')" "$apks/shrunk-test.apk"
# The probe's own tests, without Slint's Java: the native library here is another commit's and brings its own.
app="$mail/platform/android/gradle/app"; rm -rf "$app/src/androidTest/java/dev"; sed -i '/i-slint-backend-android-activity\/java/d' "$app/build.gradle.kts"; find "$app/src/androidTest/java" -name "*.java" -delete
cp "$probe/GoogleProbe.java" "$app/src/androidTest/java/com/flectar/mail/"
g :app:assembleShrunkAndroidTest; cp "$(find "$o/apk/androidTest/shrunk" -name '*.apk')" "$apks/shrunk-google.apk"
g -PtestBuildType=debug :app:assembleDebug :app:assembleDebugAndroidTest; cp "$o/apk/debug/app-debug.apk" "$apks/debug.apk"; cp "$(find "$o/apk/androidTest/debug" -name '*.apk')" "$apks/debug-google.apk"
ls -l "$apks"
{ python3 "$probe/sizes.py" "$apks" reports
python3 - "$mail/scripts/verify-android-native.py" "$apks/release.apk" <<'P'
import importlib.util, sys
s = importlib.util.spec_from_file_location("v", sys.argv[1]); v = importlib.util.module_from_spec(s); s.loader.exec_module(v)
# This probe packs one look's library under both names, so the second has the first one's SONAME.
real = v.verify_soname; v.verify_soname = lambda data, name: None if name.endswith("_look.so") else real(data, name); v.verify_apk(sys.argv[2])
P
python3 "$probe/needs.py" "$apks/shrunk.apk" "$apks/shrunk-test.apk"
python3 - "$apks" "$probe" <<'P'
import collections, contextlib, io, sys, zipfile
sys.path.insert(0, sys.argv[2]); from needs import dexes, parse
def classes(n):
    c = {}
    for d in dexes(f"{sys.argv[1]}/{n}.apk"): c.update(parse(d)[2])
    return c
a, b = classes("release"), classes("shrunk")
print("classes of the release:", len(a), "| of them other or missing in the package for the tests:", sorted(k for k in a if a[k] != b.get(k))[:40])
print("classes only in the package for the tests:", collections.Counter("/".join(k.split("/")[:2]) for k in b.keys() - a.keys()).most_common(20))
r, s = (zipfile.ZipFile(f"{sys.argv[1]}/{n}.apk") for n in ("release", "shrunk"))
a, b = ({i.filename: i.CRC for i in z.infolist() if not i.filename.startswith("META-INF/")} for z in (r, s))
print("other files that differ:", sorted(k for k in a.keys() | b.keys() if a.get(k) != b.get(k)))
P
tools="$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)"; "$tools/dexdump" "$apks/release.apk" > dump.txt
echo "== lines of Notifications.withdraw and of a class of Google's"
awk '/Class descriptor/{c=$NF} c ~ /mail\/Notifications;/ && /name .*withdraw/{p=1} p{print} p && /locals/{exit}' dump.txt | head -30; grep -n -A4 "static void withdraw" "$mail/platform/android/gradle/app/src/main/java/com/flectar/mail/Notifications.java"
grep "source_file_idx" dump.txt | sed 's/.*(//' | sort | uniq -c | sort -rn | head -5
awk '/Class descriptor/{c=$NF} c ~ /common\/GoogleApiAvailability;/ && /positions/{p=1} p{print; n++} n>6{exit}' dump.txt; } | tee reports/facts.txt
rm -f dump.txt
