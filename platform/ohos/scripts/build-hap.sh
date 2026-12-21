#!/bin/sh
# Build an OHOS hap for this repo: Rust cdylib -> ArkTS shell abc -> staging -> sign.
#
# APP=demo (default) builds the Slint backend demo; APP=mail builds the
# flectar-mail shell (both share the ArkTS project; the XComponent page
# template selects the native library).
#
# Signing modes:
#   default         Debug signing. Explicit material is required: set
#                   DEBUG_PROFILE, DEBUG_CERT and DEBUG_P12 (plus
#                   DEBUG_KEY_ALIAS, and DEBUG_KEY_PWD/DEBUG_STORE_PWD or
#                   DEBUG_PWD_FILE). A build without it stops before compiling.
#   RELEASE_SIGN=1  AGC release material passed through the environment
#                   (RELEASE_P12, RELEASE_CERT, RELEASE_PROFILE, key alias and
#                   passwords) and applied by hap-sign-tool directly.
#   SKIP_SIGN=1     Stop at the unsigned hap (build-only CI and pull-request
#                   checks, which must never touch signing material).
#
# Scanner modes:
#   SCAN_KIT=auto   HarmonyOS when the HarmonyOS tools with Scan Kit are found
#                   (HARMONY_CLT_ROOT, or the newest HNP install); otherwise
#                   OpenHarmony. RELEASE_SIGN=1 stops instead of falling back.
#   SCAN_KIT=harmony
#                   HarmonyOS SDK + Scan Kit. Requires HARMONY_CLT_ROOT (the
#                   DevEco/CLI tools tree with sdk/default/hms).
#   SCAN_KIT=openharmony
#                   OpenHarmony SDK; Scan Kit is not part of it. No scanner,
#                   but codes and displayed QR codes still pair devices.
#
# Both debug and release profiles are checked before the build: the profile
# must name $BUNDLE, have the mode's type (debug/release), and not be expired.
set -e

HERE=$(cd "$(dirname "$0")" && pwd)
PLATFORM_DIR=$(dirname "$HERE")
REPO_DIR=$(cd "$PLATFORM_DIR/../.." && pwd)
# shellcheck disable=SC1091
. "$HERE/env.sh"

log() { printf '[build-hap] %s\n' "$*"; }
die() { printf '[build-hap] ERROR: %s\n' "$*" >&2; exit 1; }

SDK="$OHOS_SDK_ROOT"
SHELL_DIR="$PLATFORM_DIR/shell"
BUILD_DIR="$PLATFORM_DIR/build"
STAGE="$BUILD_DIR/hap-stage"
# The hap carries the application version: versionName is the root crate
# version and versionCode follows the Android sequence (alpha < beta < rc <
# release < the next patch), so store uploads stay monotonic.
# VERSION_NAME/VERSION_CODE override.
APP_VERSION="$(sed -n '/^\[package\]$/,/^\[/s/^version = "\([^"]*\)"/\1/p' "$REPO_DIR/Cargo.toml" | head -n 1)"
[ -n "$APP_VERSION" ] || die "cannot read the application version from Cargo.toml"
VERSION_NAME="${VERSION_NAME:-$APP_VERSION}"
if [ -z "${VERSION_CODE:-}" ]; then
    VERSION_CODE=$(python3 "$REPO_DIR/scripts/android-version-code.py" "$APP_VERSION") \
        || die "unsupported application version: $APP_VERSION"
fi
[ "$VERSION_CODE" -gt 0 ] && [ "$VERSION_CODE" -le 2147483647 ] || die "versionCode out of range: $VERSION_CODE"
log "version: $VERSION_NAME ($VERSION_CODE)"

# APP selects which native module the shell loads (page template + cdylib).
APP="${APP:-demo}"
case "$APP" in
    demo) CRATE="slint-ohos-demo"; LIB="slint_ohos_demo" ;;
    mail) CRATE="flectar-mail-ohos"; LIB="flectar_mail_ohos" ;;
    *) die "APP must be demo or mail (got: $APP)" ;;
esac
# The demo must not install over the real mail app. Keep the mail bundle stable
# for store uploads and signing profiles; BUNDLE still overrides either value.
if [ "$APP" = demo ]; then
    BUNDLE="${BUNDLE:-com.flectar.demo}"
else
    BUNDLE="${BUNDLE:-com.flectar.mail}"
fi
log "bundle: $BUNDLE"
UNSIGNED="$BUILD_DIR/$LIB-unsigned.hap"
SIGNED="$BUILD_DIR/$LIB-signed.hap"

# HarmonyOS command-line tools (DevEco/CLT) for the HarmonyOS flavour. Their
# SDK has its own layout, sdk/default/{openharmony,hms}, and the hms tree holds
# Scan Kit. The newest install wins; set HARMONY_CLT_ROOT to pick another.
HARMONY_CLT_ROOT="${HARMONY_CLT_ROOT:-}"
if [ -z "$HARMONY_CLT_ROOT" ] && [ -d /data/service/hnp/hmos-clt.org ]; then
    HARMONY_CLT_ROOT=$(python3 - /data/service/hnp/hmos-clt.org <<'PY'
import pathlib
import re
import sys

roots = [path for path in pathlib.Path(sys.argv[1]).iterdir()
         if (path / "sdk/default/hms/ets/kits/@kit.ScanKit.d.ts").is_file()]
if roots:
    print(max(roots, key=lambda path: [int(n) for n in re.findall(r"[0-9]+", path.name)]))
PY
) || die "cannot list the HarmonyOS tools under /data/service/hnp/hmos-clt.org"
fi
HARMONY_CLT_ROOT="${HARMONY_CLT_ROOT%/}"
if [ -n "$HARMONY_CLT_ROOT" ]; then
    HARMONY_SDK_ROOT="${HARMONY_SDK_ROOT:-$HARMONY_CLT_ROOT/sdk}"
    HARMONY_NODE_HOME="${HARMONY_NODE_HOME:-$HARMONY_CLT_ROOT/node/bin}"
    HARMONY_HVIGOR="${HARMONY_HVIGOR:-$HARMONY_CLT_ROOT/hvigor/bin/hvigorw}"
    HARMONY_HAP_SIGN_TOOL="${HARMONY_HAP_SIGN_TOOL:-$HARMONY_SDK_ROOT/default/openharmony/toolchains/lib/hap-sign-tool}"
fi

# SCAN_KIT selects both the ArkTS scanner module and the SDK/toolchain. A
# signed release never falls back to OpenHarmony on its own: that hap has no
# scanner, so it has to be asked for.
SCAN_KIT="${SCAN_KIT:-auto}"
case "$SCAN_KIT" in
    auto)
        if [ -n "$HARMONY_CLT_ROOT" ] \
            && [ -f "$HARMONY_SDK_ROOT/default/hms/ets/kits/@kit.ScanKit.d.ts" ]; then
            SCAN_KIT=harmony
        elif [ "${RELEASE_SIGN:-0}" = "1" ]; then
            die "RELEASE_SIGN=1 needs the HarmonyOS tools with Scan Kit; set SCAN_KIT=openharmony to sign an OpenHarmony hap"
        else
            SCAN_KIT=openharmony
        fi
        ;;
    harmony|openharmony) ;;
    *) die "SCAN_KIT must be auto, harmony or openharmony (got: $SCAN_KIT)" ;;
esac
if [ "$SCAN_KIT" = harmony ]; then
    FEATURE_ARGS=""
    [ -n "$HARMONY_CLT_ROOT" ] || die "HarmonyOS build needs HARMONY_CLT_ROOT"
    [ -f "$HARMONY_SDK_ROOT/default/hms/ets/kits/@kit.ScanKit.d.ts" ] \
        || die "HarmonyOS SDK with Scan Kit not found under $HARMONY_SDK_ROOT"
    [ -x "$HARMONY_HVIGOR" ] || die "hvigor not found: $HARMONY_HVIGOR"
    [ -x "$HARMONY_NODE_HOME/node" ] || die "node not found: $HARMONY_NODE_HOME/node"
    HAP_SIGN_TOOL="${HARMONY_HAP_SIGN_TOOL:-$HAP_SIGN_TOOL}"
else
    FEATURE_ARGS="--no-default-features"
fi
log "scan kit: $SCAN_KIT"
# The HarmonyOS mail hap keeps its established name and the OpenHarmony one
# gets its own, so neither build overwrites the other's hap. The demo has no
# scanner, so both of its flavours are the same app and keep the name
# run-device.sh installs by default.
if [ "$SCAN_KIT" = openharmony ] && [ "$APP" = mail ]; then
    UNSIGNED="$BUILD_DIR/$LIB-openharmony-unsigned.hap"
    SIGNED="$BUILD_DIR/$LIB-openharmony-signed.hap"
fi

NODE_BIN="$(command -v node || true)"
[ -n "$NODE_BIN" ] || NODE_BIN="$HOME/.harmonybrew/bin/node"
HVIGOR_JS="${HVIGOR_JS:-$HOME/arkts-build/node_modules/@ohos/hvigor/bin/hvigor.js}"
JAVA_HOME="${JAVA_HOME:-$HOME/.harmonybrew/opt/openjdk@17}"
# Explicit debug material for the AGC debug profile. No path is assumed here:
# set DEBUG_PROFILE, DEBUG_CERT and DEBUG_P12 for the bundle being built.
DEBUG_PROFILE="${DEBUG_PROFILE:-}"
DEBUG_CERT="${DEBUG_CERT:-}"
DEBUG_P12="${DEBUG_P12:-}"
DEBUG_KEY_ALIAS="${DEBUG_KEY_ALIAS:-releasekey}"
DEBUG_KEY_PWD="${DEBUG_KEY_PWD:-}"
DEBUG_STORE_PWD="${DEBUG_STORE_PWD:-}"
DEBUG_PWD_FILE="${DEBUG_PWD_FILE:-}"
HVIGOR_LOG="$BUILD_DIR/hvigor.log"

# Print the bundle name, type and not-after of a signed profile. The tool
# writes the profile to -outFile once its signature verifies: the native
# hap-sign-tool writes the profile itself, the Java one wraps it as
# {"verifiedPassed", "message", "content"}.
profile_fields() {
    mkdir -p "$BUILD_DIR"
    PROFILE_JSON="$BUILD_DIR/.profile-check.json"
    rm -f "$PROFILE_JSON"
    PROFILE_STATUS=1
    if "$HAP_SIGN_TOOL" verify-profile -inFile "$1" -outFile "$PROFILE_JSON" >/dev/null 2>&1 \
        && python3 - "$PROFILE_JSON" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as file:
    profile = json.load(file)
if "verifiedPassed" in profile and "content" in profile:
    if profile["verifiedPassed"] is not True:
        sys.exit(1)
    profile = profile["content"]
bundle_info = profile.get("bundle-info") or {}
validity = profile.get("validity") or {}
print(bundle_info.get("bundle-name") or profile.get("bundle-name", ""))
print(profile.get("type", ""))
print(validity.get("not-after", 0))
PY
    then
        PROFILE_STATUS=0
    fi
    rm -f "$PROFILE_JSON"
    return "$PROFILE_STATUS"
}

# Check a profile before the build: it must name the bundle, have the expected
# debug/release type, and still be valid.
validate_profile() {
    CHECK_PROFILE=$1
    CHECK_TYPE=$2
    [ -f "$CHECK_PROFILE" ] || die "profile not found: $CHECK_PROFILE"
    CHECK_FIELDS="$(profile_fields "$CHECK_PROFILE")" \
        || die "cannot read profile: $CHECK_PROFILE"
    CHECK_BUNDLE="$(printf '%s\n' "$CHECK_FIELDS" | sed -n '1p')"
    CHECK_PROFILE_TYPE="$(printf '%s\n' "$CHECK_FIELDS" | sed -n '2p')"
    CHECK_NOT_AFTER="$(printf '%s\n' "$CHECK_FIELDS" | sed -n '3p')"
    [ "$CHECK_BUNDLE" = "$BUNDLE" ] \
        || die "profile $CHECK_PROFILE is for '$CHECK_BUNDLE', not '$BUNDLE'"
    [ "$CHECK_PROFILE_TYPE" = "$CHECK_TYPE" ] \
        || die "profile $CHECK_PROFILE is type '$CHECK_PROFILE_TYPE', not '$CHECK_TYPE'"
    case "$CHECK_NOT_AFTER" in
        ''|*[!0-9]*) ;;
        *)
            [ "$CHECK_NOT_AFTER" -gt "$(date +%s)" ] \
                || die "profile $CHECK_PROFILE expired (not-after $CHECK_NOT_AFTER)"
            ;;
    esac
}

if [ "$SCAN_KIT" = openharmony ]; then
    [ -f "$HVIGOR_JS" ] || die "hvigor not found: $HVIGOR_JS"
fi
[ -d "$JAVA_HOME" ] || die "JAVA_HOME not found: $JAVA_HOME"

# Check signing material before the long Rust build, not after it.
if [ "${SKIP_SIGN:-0}" != "1" ]; then
    [ -x "$HAP_SIGN_TOOL" ] || die "hap-sign-tool not found: $HAP_SIGN_TOOL"
    if [ "${RELEASE_SIGN:-0}" = "1" ]; then
        : "${RELEASE_P12:?RELEASE_SIGN=1 needs RELEASE_P12 (AGC keystore .p12)}"
        : "${RELEASE_CERT:?RELEASE_SIGN=1 needs RELEASE_CERT (AGC app certificate)}"
        : "${RELEASE_PROFILE:?RELEASE_SIGN=1 needs RELEASE_PROFILE (signed .p7b profile)}"
        : "${RELEASE_KEY_ALIAS:?RELEASE_SIGN=1 needs RELEASE_KEY_ALIAS}"
        : "${RELEASE_KEY_PWD:?RELEASE_SIGN=1 needs RELEASE_KEY_PWD}"
        : "${RELEASE_STORE_PWD:?RELEASE_SIGN=1 needs RELEASE_STORE_PWD}"
        [ -f "$RELEASE_P12" ] || die "release keystore not found: $RELEASE_P12"
        [ -f "$RELEASE_CERT" ] || die "release certificate not found: $RELEASE_CERT"
        validate_profile "$RELEASE_PROFILE" release
    else
        if [ -z "$DEBUG_PROFILE" ] || [ -z "$DEBUG_CERT" ] || [ -z "$DEBUG_P12" ]; then
            die "debug signing needs DEBUG_PROFILE, DEBUG_CERT and DEBUG_P12; set SKIP_SIGN=1 to build unsigned"
        fi
        [ -f "$DEBUG_P12" ] || die "debug keystore not found: $DEBUG_P12"
        [ -f "$DEBUG_CERT" ] || die "debug certificate not found: $DEBUG_CERT"
        if [ -z "$DEBUG_KEY_PWD" ] && [ -z "$DEBUG_STORE_PWD" ] && [ -n "$DEBUG_PWD_FILE" ]; then
            [ -f "$DEBUG_PWD_FILE" ] || die "debug password file not found: $DEBUG_PWD_FILE"
        fi
        [ -n "$DEBUG_KEY_PWD" ] || [ -n "$DEBUG_STORE_PWD" ] || [ -n "$DEBUG_PWD_FILE" ] \
            || die "debug signing needs DEBUG_KEY_PWD, DEBUG_STORE_PWD or DEBUG_PWD_FILE"
        validate_profile "$DEBUG_PROFILE" debug
    fi
fi

mkdir -p "$BUILD_DIR"

# hvigor builds a copy of the shell project, made fresh for each build. The
# per-build edits below (the flavour's build profile, the bundle and version in
# app.json5, the generated pages, local.properties) then never touch a tracked
# file, however the build ends, and no earlier build's output can leak in.
WORK_SHELL="$BUILD_DIR/shell"
rm -rf "$WORK_SHELL"
mkdir -p "$WORK_SHELL"
cp -R "$SHELL_DIR/." "$WORK_SHELL/"
rm -rf "$WORK_SHELL/entry/build" "$WORK_SHELL/.hvigor"
# The pages folder only holds the pages generated below, so a fresh checkout
# has none, and an IDE build's copies must not come along.
rm -f "$WORK_SHELL/entry/src/main/ets/pages/Index.ets" \
    "$WORK_SHELL/entry/src/main/ets/pages/ScanQr.ets" \
    "$WORK_SHELL/entry/src/main/ets/pages/FileStaging.ets"
mkdir -p "$WORK_SHELL/entry/src/main/ets/pages"
SHELL_DIR="$WORK_SHELL"

# 0. hvigor prerequisites ----------------------------------------------------
# The HarmonyOS SDK has its own layout (sdk/default/{openharmony,hms}) and the
# DevEco/CLI hvigor resolves it directly. The OpenHarmony SDK is flat, so its
# components are linked into the version-nested root hvigor expects.
if [ "$SCAN_KIT" = harmony ]; then
    [ -f "$HARMONY_SDK_ROOT/default/sdk-pkg.json" ] \
        || die "HarmonyOS SDK not found under $HARMONY_SDK_ROOT/default"
    printf 'sdk.dir=%s\nnodejs.dir=%s\n' "$HARMONY_SDK_ROOT" "$(dirname "$HARMONY_NODE_HOME")" \
        > "$SHELL_DIR/local.properties"
else
    # hvigor resolves SDK components through a version-nested root referenced
    # from local.properties (`sdk.dir=<root>/<platform-version>/<component>`).
    SDK_ROOT="$BUILD_DIR/sdk"
    PLATFORM_VERSION="26.0.0"
    if [ ! -e "$SDK_ROOT/$PLATFORM_VERSION/ets" ]; then
        rm -rf "$SDK_ROOT"
        mkdir -p "$SDK_ROOT/$PLATFORM_VERSION"
        for component in ets js native previewer toolchains; do
            [ -e "$SDK/$component" ] && ln -s "$SDK/$component" "$SDK_ROOT/$PLATFORM_VERSION/$component"
        done
    fi
    printf 'sdk.dir=%s\nnodejs.dir=%s\n' "$SDK_ROOT" "$(dirname "$(dirname "$NODE_BIN")")" \
        > "$SHELL_DIR/local.properties"
fi

# 1. Rust cdylib -------------------------------------------------------------
# PROFILE=debug builds faster for first bring-up; release is the default.
PROFILE="${PROFILE:-release}"
if [ "$PROFILE" = debug ]; then
    CARGO_PROFILE_ARG=""
    SO_DIR="debug"
else
    CARGO_PROFILE_ARG="--release"
    SO_DIR="release"
fi
log "cargo build $PROFILE -p $CRATE $FEATURE_ARGS"
( cd "$PLATFORM_DIR" && CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-3}" cargo build $CARGO_PROFILE_ARG -p "$CRATE" $FEATURE_ARGS )
SO="$REPO_DIR/target/$SO_DIR/lib$LIB.so"
[ -f "$SO" ] || die "cdylib not found: $SO"

# 2. ArkTS shell -> modules.abc ----------------------------------------------
# hvigor's own PackageHap step needs the packing tool jar the SDK mirror lacks;
# the ArkTS output below is what matters (same approach as the workload's
# build-arkts-shell.sh, which tolerates that failure).
# NODE_PATH lets the generated hvigorfile.ts resolve `@ohos/hvigor-ohos-plugin`
# from the shared hvigor install (this project is not nested under its
# node_modules directory).
# The XComponent page pins the `libraryname`; pick the template for this APP.
# The mail page imports ScanQr, the one module that differs by flavour
# (HarmonyOS uses Scan Kit, OpenHarmony reports it unavailable), and the
# shared bounded-copy helper.
cp "$SHELL_DIR/page-templates/Index.$APP.ets" "$SHELL_DIR/entry/src/main/ets/pages/Index.ets"
if [ "$APP" = mail ]; then
    cp "$SHELL_DIR/page-templates/ScanQr.$SCAN_KIT.ets" "$SHELL_DIR/entry/src/main/ets/pages/ScanQr.ets"
    cp "$SHELL_DIR/page-templates/FileStaging.ets" "$SHELL_DIR/entry/src/main/ets/pages/FileStaging.ets"
fi
# Align AppScope/app.json5 with the selected bundle for this build: hvigor
# generates the ArkTS BuildProfile from it, so a BUNDLE override must reach
# this file as well as the final module.json.
APP_JSON5="$SHELL_DIR/AppScope/app.json5"
# The HarmonyOS hvigor rejects an OpenHarmony runtimeOS, so the two products
# live in separate profile files. build-profile.json5 is HarmonyOS; the copy
# takes the OpenHarmony one for that flavour.
if [ "$SCAN_KIT" = openharmony ]; then
    cp "$SHELL_DIR/build-profile.openharmony.json5" "$SHELL_DIR/build-profile.json5"
fi
sed -i "s/bundleName: '[^']*'/bundleName: '$BUNDLE'/" "$APP_JSON5"
sed -i "s/versionCode: [0-9]*/versionCode: $VERSION_CODE/" "$APP_JSON5"
sed -i "s/versionName: '[^']*'/versionName: '$VERSION_NAME'/" "$APP_JSON5"
log "hvigor assembleHap (compile step; PackageHap failure is tolerated)"
if [ "$SCAN_KIT" = harmony ]; then
    ( cd "$SHELL_DIR" && \
      env -i PATH="$HARMONY_NODE_HOME:$JAVA_HOME/bin:/usr/bin:/bin" HOME="$HOME" \
          NODE_HOME="$HARMONY_NODE_HOME" \
          JAVA_HOME="$JAVA_HOME" \
          OHOS_BASE_SDK_HOME="$HARMONY_SDK_ROOT" DEVECO_SDK_HOME="$HARMONY_SDK_ROOT" \
          externalApiPaths="$HARMONY_SDK_ROOT/default/hms/ets" \
          "$HARMONY_HVIGOR" \
            assembleHap -m module -p module=entry@default -p product=default -p buildMode="$PROFILE" \
            > "$HVIGOR_LOG" 2>&1 ) || true
else
    ( cd "$SHELL_DIR" && \
      env -i PATH="$(dirname "$NODE_BIN"):$JAVA_HOME/bin:/usr/bin:/bin" HOME="$HOME" \
          NODE_PATH="$HOME/arkts-build/node_modules" \
          HVIGOR_USER_HOME="$BUILD_DIR/hvigor-openharmony" \
          JAVA_HOME="$JAVA_HOME" \
          OHOS_BASE_SDK_HOME="$SDK" DEVECO_SDK_HOME="$SDK" \
          externalApiPaths="$SDK/ets/api:$SDK/ets/kits:$SDK/ets/arkts" \
          "$NODE_BIN" "$HVIGOR_JS" \
            assembleHap -m module -p module=entry@default -p product=default -p buildMode="$PROFILE" \
            > "$HVIGOR_LOG" 2>&1 ) || true
fi

ABC="$(find "$SHELL_DIR/entry/build" -name modules.abc -path '*loader_out*' 2>/dev/null | head -1)"
[ -n "$ABC" ] || die "modules.abc not produced (see $HVIGOR_LOG)"
if grep -q 'Failed :entry:default@CompileArkTS' "$HVIGOR_LOG"; then
    tail -20 "$HVIGOR_LOG" | sed 's/^/    /'
    die "ArkTS compilation failed (see $HVIGOR_LOG)"
fi
# The module table is the runtime contract: an OpenHarmony hap must not
# depend on any HMS module at startup, and the HarmonyOS mail hap must carry
# Scan Kit. Python reads the raw bytes, so the check never depends on which
# strings or grep the system has.
python3 - "$ABC" "$SCAN_KIT" "$APP" <<'PY' || die "modules.abc does not match the $SCAN_KIT flavour"
import sys

data = open(sys.argv[1], "rb").read()
flavour, app = sys.argv[2], sys.argv[3]
if flavour == "openharmony" and b"@hms:" in data:
    sys.exit("modules.abc imports an HMS module")
if flavour == "harmony" and app == "mail" and b"@hms:core.scan" not in data:
    sys.exit("modules.abc does not import Scan Kit")
PY
log "modules.abc: $ABC"

# 3. hap staging -------------------------------------------------------------
log "staging hap layout"
rm -rf "$STAGE"
mkdir -p "$STAGE/ets" "$STAGE/libs/arm64-v8a"
cp "$ABC" "$STAGE/ets/modules.abc"
cp "$SO" "$STAGE/libs/arm64-v8a/"

# Prebuilt native libraries (libpdfium.so, fetching: scripts/fetch-pdfium.sh).
# The hap signing (signCode 1) covers every libs/** entry, so they ride along.
if [ -d "$PLATFORM_DIR/prebuilt/arm64" ]; then
    for lib in "$PLATFORM_DIR"/prebuilt/arm64/*.so; do
        [ -e "$lib" ] && cp "$lib" "$STAGE/libs/arm64-v8a/"
    done
    # The OHOS PDFium archive is distributed unstripped. Strip the staged
    # copy for release haps; the source archive stays untouched so its pinned
    # checksum remains meaningful.
    if [ "$PROFILE" = release ] && [ -x "$SDK/native/llvm/bin/llvm-strip" ]; then
        for lib in "$STAGE"/libs/arm64-v8a/*.so; do
            [ -e "$lib" ] && "$SDK/native/llvm/bin/llvm-strip" --strip-unneeded "$lib"
        done
    fi
fi

MERGED_JSON="$(find "$SHELL_DIR/entry/build" -name module.json -path '*merge_profile*' 2>/dev/null | head -1)"
if [ -n "$MERGED_JSON" ]; then
    cp "$MERGED_JSON" "$STAGE/module.json"
else
    die "merged module.json not found under hvigor build output"
fi

# The module.json field injections happen after the resource compile below,
# because they need the compiler's resolved resource ids (id table output).


# HarmonyOS hvigor already emits the V2 resources.index DevEco haps carry, so
# use it as is. OpenHarmony hvigor's CompileResource feeds restool a config
# carrying `compression`, which emits a legacy index this device cannot load;
# rebuild it from the same config without `compression`.
if [ "$SCAN_KIT" = harmony ]; then
    RES_OUT="$SHELL_DIR/entry/build/default/intermediates/res/default"
    [ -f "$RES_OUT/resources.index" ] \
        || die "hvigor resources.index not found: $RES_OUT/resources.index"
else
    RES_CFG="$(find "$SHELL_DIR/entry/build" -name resConfig.json -path '*intermediates/res/*' 2>/dev/null | head -1)"
    [ -n "$RES_CFG" ] || die "hvigor resConfig.json not found under the build output"
    RES_OUT="$BUILD_DIR/res-out"
    rm -rf "$RES_OUT"
    mkdir -p "$RES_OUT"
    python3 - "$RES_CFG" "$RES_OUT" <<'PY'
import json, sys
config = json.load(open(sys.argv[1]))
out = sys.argv[2]
config.pop("compression", None)
config["output"] = out
config["ResourceTable"] = [f"{out}/ResourceTable.h", f"{out}/ResourceTable.ts"]
# The index format follows the manifest's SDK coordinates: an OpenHarmony
# target makes restool emit the legacy format this device cannot load. Patch
# the manifest restool validates against to the device's HarmonyOS values.
manifest = json.load(open(config["configPath"]))
app = manifest["app"]
app["compileSdkVersion"] = "6.1.0.105"
app["compileSdkType"] = "HarmonyOS"
app["targetAPIVersion"] = 60100023
app["minAPIVersion"] = 60100023
app["apiReleaseType"] = "Release"
with open(f"{out}/module.json", "w") as f:
    json.dump(manifest, f)
config["configPath"] = f"{out}/module.json"
# `ids`/`definedIds` keep the paths hvigor generated: restool reads the
# existing id table there and writes it back.
with open(f"{out}/resConfig.json", "w") as f:
    json.dump(config, f)
PY
    log "compiling resources (restool, V2 index)"
    "$SDK/toolchains/restool" -l "$RES_OUT/resConfig.json" > "$BUILD_DIR/restool.log" 2>&1 || {
        tail -5 "$BUILD_DIR/restool.log" | sed 's/^/    /'
        die "restool failed (see $BUILD_DIR/restool.log)"
    }
    [ -f "$RES_OUT/resources.index" ] || die "restool produced no resources.index"
fi
head -c 10 "$RES_OUT/resources.index" | grep -q "RestoolV2" \
    || die "resources.index is not RestoolV2 (the device cannot load it)"
cp "$RES_OUT/resources.index" "$STAGE/resources.index"
rm -rf "$STAGE/resources"
cp -r "$RES_OUT/resources" "$STAGE/resources"
# Ship the notices and the PDFium license inside the hap. `resources/rawfile`
# is the standard location for arbitrary packaged files and is included by the
# zip step below.
mkdir -p "$STAGE/resources/rawfile/LICENSES"
cp "$REPO_DIR/THIRD_PARTY_NOTICES.md" "$STAGE/resources/rawfile/"
cp "$REPO_DIR"/LICENSES/*.txt "$STAGE/resources/rawfile/LICENSES/"
if [ -f "$PLATFORM_DIR/prebuilt/PDFium-LICENSE" ]; then
    cp "$PLATFORM_DIR/prebuilt/PDFium-LICENSE" \
        "$STAGE/resources/rawfile/LICENSES/PDFium-source-LICENSE.txt"
fi
cp "$PLATFORM_DIR/prebuilt/README.md" "$STAGE/resources/rawfile/pdfium-README.md"

# 3c. module.json injections -------------------------------------------------
# The device loads the ability from `ets/modules.abc` only when the manifest
# selects the panda VM (`virtualMachine`); without it the loader falls back to
# a per-file `ets/entryability/EntryAbility.abc` probe that fails for
# modules.abc-only haps. hvigor does not inject it; the workload's own
# packaging does (templates/module.json.template).
# deviceTypes: 2in1/tablet/phone (not 'default') — the desktop otherwise runs
# the window in phone-compatibility mode at ~0.59x and fonts look tiny.
# requestPermissions: without ohos.permission.INTERNET every socket operation
# (loopback OAuth listener, IMAP/SMTP) fails with EPERM, which surfaces as
# "OAuth failed: io error: Operation not permitted (os error 1)".
# READ_PASTEBOARD is declared by the module: pasting needs it, but the hap
# only installs with an ACL-enabled profile that lists the permission
# (otherwise the installer reports "grant request permissions failed").
# Copying needs no permission.
# SDK coordinates: the resource compiler only emits the V2 `resources.index`
# the device can load for HarmonyOS targets; DevEco-built haps carry these
# exact values.
# Resolved ids: hvigor's PackageHap step (unavailable here; it needs the
# packing-tool jar) normally resolves `$string:`/`$media:` references into the
# numeric `labelId`/`iconId`/... fields. Without them the launcher falls back
# to the bundle name with a blank icon, and the runtime lookup of the app's own
# resources fails ("Invalid resource ID ... not found in loaded hap/hsp
# packages"). Inject the same fields from the compiler's id table.
IDS_JSON="$(find "$SHELL_DIR/entry/build" -path '*ids_map/id_defined.json' 2>/dev/null | head -1)"
[ -n "$IDS_JSON" ] || die "id_defined.json not found under the hvigor build output"
python3 - "$STAGE/module.json" "$IDS_JSON" "$BUNDLE" <<'PY'
import json, sys
path, ids_path, bundle_name = sys.argv[1], sys.argv[2], sys.argv[3]
with open(ids_path) as f:
    records = json.load(f)["record"]
ids = {f"{record['type']}:{record['name']}": int(record["id"], 16) for record in records}
with open(path) as f:
    manifest = json.load(f)
module = manifest["module"]
module["compileMode"] = "esmodule"
module["virtualMachine"] = "ark13.0.1.0"
module["deviceTypes"] = ["2in1", "tablet", "phone"]
module.setdefault("libIsolation", True)
permissions = module.setdefault("requestPermissions", [])
if not any(entry.get("name") == "ohos.permission.INTERNET" for entry in permissions):
    permissions.append({"name": "ohos.permission.INTERNET"})
# The packing tool resolves `$string:` reasons through the resource table; the
# permission dialog needs the numeric reasonId.
for entry in permissions:
    reason = entry.get("reason")
    if isinstance(reason, str) and reason.startswith("$string:"):
        key = "string:" + reason[len("$string:"):]
        if key in ids:
            entry["reasonId"] = ids[key]
app = manifest["app"]
app["bundleName"] = bundle_name
app["compileSdkVersion"] = "6.1.0.105"
app["compileSdkType"] = "HarmonyOS"
app["targetAPIVersion"] = 60100023
app["minAPIVersion"] = 60100023
app["apiReleaseType"] = "Release"

def put(target, field, key):
    if key in ids:
        target[field] = ids[key]

put(app, "labelId", "string:app_name")
put(app, "iconId", "media:app_icon")
# Alternate icons name their media at build time; the runtime bundle manager
# looks up the numeric iconId, as it does for the primary app icon.
for alternate in app.get("alternateIcons", []):
    if not isinstance(alternate, dict):
        continue
    icon = alternate.get("icon")
    if isinstance(icon, str) and icon.startswith("$media:"):
        key = "media:" + icon[len("$media:"):]
        # Without its id the system keeps the icon but can't switch to it.
        if key not in ids:
            sys.exit(f"alternate icon {alternate.get('name')!r}: {icon} is not a resource")
        alternate["iconId"] = ids[key]
put(module, "descriptionId", "string:module_desc")
for ability in module.get("abilities", []):
    put(ability, "descriptionId", "string:EntryAbility_desc")
    put(ability, "labelId", "string:EntryAbility_label")
    put(ability, "iconId", "media:app_icon")
    put(ability, "startWindowIconId", "media:app_icon")
    put(ability, "startWindowBackgroundId", "color:start_window_background")
with open(path, "w") as f:
    json.dump(manifest, f, indent="\t")
PY

# 4. zip into an unsigned hap -----------------------------------------------
# -D: no directory entries. BMS's GetNativeLibraryFileNames counts every
# `libs/<abi>/...` zip entry - including the `libs/<abi>/` directory itself -
# as a native library, and the install then fails signature enforcement when
# the SoInfo segment has one entry fewer than that count.
# resources.index and resources/** are STORED (like DevEco-packed haps): the
# device's resource manager reads the index straight out of the installed hap
# and cannot load it from a deflated entry — the app then has no resources at
# all (raw "$string:" labels, default launcher icon, 9001001 lookups).
# ets/**/*.abc (the compiled ArkTS module) is STORED too: the isolated
# WorkScheduler extension process mmaps its bytecode straight from the installed
# hap. A deflated entry fails with "Entry is compressed for safe" and the
# extension process exits before the ability loads.
log "packing unsigned hap"
rm -f "$UNSIGNED" "$SIGNED"
python3 - "$UNSIGNED" "$STAGE" <<'PY'
import os, sys, zipfile
out, stage = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as archive:
    for root, _dirs, files in os.walk(stage):
        for name in files:
            path = os.path.join(root, name)
            entry = os.path.relpath(path, stage)
            stored = (
                entry == "resources.index"
                or entry.startswith("resources/")
                or (entry.startswith("ets/") and entry.endswith(".abc"))
            )
            archive.write(
                path,
                entry,
                compress_type=zipfile.ZIP_STORED if stored else zipfile.ZIP_DEFLATED,
            )
PY
log "unsigned: $UNSIGNED ($(stat -c%s "$UNSIGNED") bytes)"

# 5. sign --------------------------------------------------------------------
# SKIP_SIGN=1 stops at the unsigned hap (build-only CI; pull request checks
# never touch signing material). RELEASE_SIGN=1 uses the AGC release material:
#   RELEASE_P12 (keystore) RELEASE_CERT (app certificate) RELEASE_PROFILE (signed .p7b)
#   RELEASE_KEY_ALIAS RELEASE_KEY_PWD RELEASE_STORE_PWD
# Otherwise explicit DEBUG_* material signs a debug hap. Both profiles were
# checked before the build; debug signing is local-only, so the password never
# reaches CI.
if [ "${SKIP_SIGN:-0}" = "1" ]; then
    log "SKIP_SIGN=1: keeping the unsigned hap"
    SIGNED="$UNSIGNED"
elif [ "${RELEASE_SIGN:-0}" = "1" ]; then
    log "signing with the AGC release material (bundle $BUNDLE)"
    "$HAP_SIGN_TOOL" sign-app -keyAlias "$RELEASE_KEY_ALIAS" -signAlg SHA256withECDSA \
        -mode localSign -signCode 1 \
        -appCertFile "$RELEASE_CERT" -profileFile "$RELEASE_PROFILE" \
        -inFile "$UNSIGNED" -outFile "$SIGNED" \
        -keystoreFile "$RELEASE_P12" \
        -keyPwd "$RELEASE_KEY_PWD" -keystorePwd "$RELEASE_STORE_PWD" >/dev/null \
        || die "release signing failed"
    "$HAP_SIGN_TOOL" verify-app -inFile "$SIGNED" \
        -outCertChain "$BUILD_DIR/.verify-cert.cer" -outProfile "$BUILD_DIR/.verify-profile.p7b" \
        2>&1 | grep -q "verify-app success" || die "release signature verification failed"
    rm -f "$BUILD_DIR/.verify-cert.cer" "$BUILD_DIR/.verify-profile.p7b"
else
    if [ -z "$DEBUG_KEY_PWD" ] && [ -z "$DEBUG_STORE_PWD" ] && [ -n "$DEBUG_PWD_FILE" ]; then
        DEBUG_KEY_PWD="$(tr -d '\r\n' < "$DEBUG_PWD_FILE")"
        DEBUG_STORE_PWD="$DEBUG_KEY_PWD"
    fi
    [ -n "$DEBUG_KEY_PWD" ] || DEBUG_KEY_PWD="$DEBUG_STORE_PWD"
    [ -n "$DEBUG_STORE_PWD" ] || DEBUG_STORE_PWD="$DEBUG_KEY_PWD"
    log "signing with the debug material (bundle $BUNDLE)"
    "$HAP_SIGN_TOOL" sign-app -keyAlias "$DEBUG_KEY_ALIAS" -signAlg SHA256withECDSA \
        -mode localSign -signCode 1 \
        -appCertFile "$DEBUG_CERT" -profileFile "$DEBUG_PROFILE" \
        -inFile "$UNSIGNED" -outFile "$SIGNED" \
        -keystoreFile "$DEBUG_P12" \
        -keyPwd "$DEBUG_KEY_PWD" -keystorePwd "$DEBUG_STORE_PWD" >/dev/null \
        || die "debug signing failed"
    "$HAP_SIGN_TOOL" verify-app -inFile "$SIGNED" \
        -outCertChain "$BUILD_DIR/.verify-cert.cer" -outProfile "$BUILD_DIR/.verify-profile.p7b" \
        2>&1 | grep -q "verify-app success" || die "debug signature verification failed"
    rm -f "$BUILD_DIR/.verify-cert.cer" "$BUILD_DIR/.verify-profile.p7b"
fi

log "hap: $SIGNED"
