#!/bin/sh
# Fetch Huawei's Command Line Tools for Linux, which AppGallery's package is
# built and signed with. Huawei gives them only to signed-in developers, and
# they may not be passed on. So a private repository keeps Huawei's zip, as the
# files of a release named after the version: GitHub takes files of up to 2 GB
# there, so the zip is in parts whose names sort in order (docs/appgallery.md).
#
# Usage: TOOLS_REPOSITORY=owner/name GH_TOKEN=... fetch-tools.sh FOLDER
#
# In a workflow, the steps after this one find the tools through
# HARMONY_CLT_ROOT and OHOS_SDK_ROOT.
set -e

VERSION=26.0.0.865
# The tools build and sign what people install, so never unpack another file.
EXPECTED_SHA256=e5fda7d37eef11263588203d724d1b72380273d3c07535bb7d361a1d0e95cf34

die() { printf '[fetch-tools] ERROR: %s\n' "$*" >&2; exit 1; }

FOLDER="${1:?usage: fetch-tools.sh FOLDER}"
[ -n "$TOOLS_REPOSITORY" ] || die "TOOLS_REPOSITORY doesn't name the repository with the tools"
[ -n "$GH_TOKEN" ] || die "GH_TOKEN is needed to read $TOOLS_REPOSITORY"

mkdir -p "$FOLDER/parts"
gh release download "$VERSION" --repo "$TOOLS_REPOSITORY" --dir "$FOLDER/parts" \
    || die "cannot download release $VERSION of $TOOLS_REPOSITORY (has the token expired?)"
cat "$FOLDER"/parts/* > "$FOLDER/tools.zip"
rm -rf "$FOLDER/parts"
echo "$EXPECTED_SHA256  $FOLDER/tools.zip" | sha256sum -c - \
    || die "the parts don't make up Huawei's zip of $VERSION"
unzip -q "$FOLDER/tools.zip" -d "$FOLDER"
rm "$FOLDER/tools.zip"

ROOT="$FOLDER/command-line-tools"
[ -f "$ROOT/sdk/default/sdk-pkg.json" ] || die "no HarmonyOS SDK under $ROOT"
echo "installed: $ROOT"
if [ -n "$GITHUB_ENV" ]; then
    printf 'HARMONY_CLT_ROOT=%s\nOHOS_SDK_ROOT=%s\n' "$ROOT" "$ROOT/sdk/default/openharmony" >> "$GITHUB_ENV"
fi
