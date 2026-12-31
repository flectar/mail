#!/usr/bin/env bash
# core-unit-tests.sh TEST OUT
# Builds the unit tests inside the vendored Slint core (crates/i-slint-core) as
# the program OUT. Cargo can't, as the crate is no member of the workspace. This
# builds the libraries around the app's interface test TEST like ui-test-alone.sh
# (which then finds them ready), notes how the core is compiled, and compiles it
# once more with --test. With LINT=1 it prints what clippy says about it instead.
# It leaves out the tests of four modules, which need crates or a font that only
# Slint's own repository has.
#
# It compiles, so run it as a step of the shared runner, from the worktree, after
# touching the core's files. Then run OUT, with a filter such as `touch_tests`.
set -u
TEST=$1 OUT=$(readlink -m "$2")
export PATH="$HOME/.cargo/bin:$PATH"
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT
cat > "$W/note" <<WRAP
#!/usr/bin/env bash
case "\${CARGO_PKG_NAME:-}" in
  flectar-*|blitz-*|stylo*|jmap-client|spellbook) echo "skipped \$CARGO_PKG_NAME" >&2; exit 1 ;;
esac
if [ "\${CARGO_CRATE_NAME:-}" = i_slint_core ]; then printf '%s\0' "\$@" > "$W/args"; env -0 > "$W/env"; fi
exec "\$@"
WRAP
chmod +x "$W/note"
s=$SECONDS
RUSTC_WRAPPER=$W/note cargo build --locked -p flectar-mail --test "$TEST" --keep-going \
  --message-format=json > "$W/deps.json" 2> "$W/deps.log"
[ -s "$W/args" ] || { echo "the core wasn't compiled, touch its files first"; tail -n 20 "$W/deps.log"; exit 1; }
json=$(jq -r 'select(.reason == "compiler-artifact" and .target.name == "serde_json") | .filenames[] | select(endswith(".rlib"))' "$W/deps.json" | tail -n 1)
echo "libraries: $((SECONDS - s)) s"; s=$SECONDS
python3 -I - "$W" "$OUT" "$json" "${LINT:-0}" <<'PY'
import glob, os, sys
notes, out, serde_json, lint = sys.argv[1:5]
read = lambda name: open(f"{notes}/{name}", "rb").read().decode().split("\0")[:-1]
args, env = read("args"), dict(e.split("=", 1) for e in read("env"))
drop = {"--crate-type", "--emit", "--out-dir", "--error-format", "--json"}
drop_c = {"extra-filename", "metadata", "opt-level", "debuginfo", "strip", "codegen-units", "incremental"}
keep, i = [], 0
while i < len(args):
    a = args[i]
    value = args[i + 1] if i + 1 < len(args) else ""
    if a in drop or a == "-C" and value.split("=")[0] in drop_c:
        i += 2
    elif a.split("=")[0] in drop or a.startswith("-C") and a[2:].split("=")[0] in drop_c:
        i += 1
    else:
        # A program needs the whole libraries, not only what they declare.
        if a.endswith(".rmeta") and os.path.exists(a.split("=")[-1][:-5] + "rlib"):
            a = a[:-5] + "rlib"
        keep.append(a)
        i += 1
# The core as a tree of links to its files, but for four whose tests are cut.
core, tree = os.path.join(env["PWD"], "crates/i-slint-core"), f"{notes}/core"
for folder, _, files in os.walk(core):
    here = os.path.join(tree, os.path.relpath(folder, core))
    os.makedirs(here, exist_ok=True)
    for name in files:
        os.symlink(os.path.join(folder, name), os.path.join(here, name))
def cut(name, change):
    text = open(f"{core}/{name}").read()
    less = change(text)
    assert less != text, name
    os.unlink(f"{tree}/{name}")
    open(f"{tree}/{name}", "w").write(less)
cut("textlayout/shaping.rs", lambda t: t[:t.index("#[cfg(test)]\nimpl")])
os.makedirs(f"{notes}/common", exist_ok=True)
os.symlink(glob.glob(os.path.expanduser('~/.cargo/registry/src/*/i-slint-common-1.19.1/sharedfontique'))[0], f"{notes}/common/sharedfontique")
cut("textlayout/sharedparley/accessibility/layout_accessibility.rs", lambda t: t[:t.index("#[cfg(test)]\nmod tests {")])
# It loads a picture of Slint's demos, which are not in the published crate.
cut("graphics/image.rs", lambda t: t.replace("#[test]\n#[cfg_attr(miri, ignore)]\nfn test_image_path_of_svg", "#[test]\n#[ignore]\nfn test_image_path_of_svg"))
cut("graphics/image/cache.rs", lambda t: t.replace("#[cfg(all(test, ", "#[cfg(all(any(), "))
keep = [f"{tree}/lib.rs" if a.endswith("i-slint-core/lib.rs") else a for a in keep]
assert f"{tree}/lib.rs" in keep, keep
if lint == "1":
    keep = ["clippy-driver"] + keep[1:] + ["--emit=metadata", "-o", f"{notes}/lint.rmeta", "-W", "clippy::all"]
    env["CLIPPY_ARGS"] = ""
else:
    keep += ["-o", out, "-C", "strip=symbols"]
keep += ["--test", "--extern", f"serde_json={serde_json}", "-C", "opt-level=0", "-C", "debuginfo=0", "-C", "codegen-units=4"]
env["PATH"] = os.environ["PATH"]
os.chdir(env["PWD"])
os.execvpe(keep[0], keep, env)
PY
e=$?
echo "i-slint-core unit tests: exit $e, $((SECONDS - s)) s"
exit $e
