#!/usr/bin/env bash
# build.sh NAME: slint-viewer 1.19.1 with this checkout's copies of Slint, as out/NAME.
# It can play events and list where everything is (trial.rs) before a picture.
set -euxo pipefail
name=$1 tree=$PWD
cp probe/viewer/trial.rs crates/i-slint-renderer-software/trial.rs
python3 - <<'P'
import re
p = 'crates/i-slint-renderer-software/lib.rs'
s = open(p).read()
assert s.count('mod scene;\n') == 1
s = s.replace('mod scene;\n', 'mod scene;\nmod trial;\n')
old = '        let window = window_adapter.window();\n        let size = window.size();\n\n        if size.width == 0 || size.height == 0 {\n            // Nothing to render\n            return Err("take_snapshot() called'
assert s.count(old) == 1
s = s.replace(old, old.replace('window();\n', 'window();\n        trial::run(self, window);\n', 1))
open(p, 'w').write(s)
import os
p = 'crates/i-slint-core/mirroring.rs'
if os.path.exists(p):
    s = open(p).read()
    old = 'static RIGHT_TO_LEFT: Cell<bool> = const { Cell::new(false) };'
    assert s.count(old) == 1
    s = s.replace(old, 'static RIGHT_TO_LEFT: Cell<bool> =\n        Cell::new(std::env::var("SLINT_TRIAL_MIRROR").as_deref() == Ok("1"));')
    # Without this the switch above isn't read.
    old = 'static ANY_RIGHT_TO_LEFT: AtomicBool = AtomicBool::new(false);'
    assert s.count(old) == 1
    s = s.replace(old, old.replace('false', 'true'))
    open(p, 'w').write(s)
P
patches=()
for c in i-slint-core i-slint-renderer-software i-slint-backend-winit i-slint-compiler vtable fontique winit smithay-clipboard; do
  patches+=(--config "patch.crates-io.$c.path=\"$tree/crates/$c\"")
done
patches+=(--config "patch.crates-io.slint-interpreter.path=\"$tree/probe/viewer/slint-interpreter\"")
cd /tmp
cargo install slint-viewer --version =1.19.1 --force --no-track --root "$tree/built" -j 4 \
  --no-default-features --features backend-winit-x11,renderer-femtovg,renderer-software "${patches[@]}"
mkdir -p "$tree/out"
strip --strip-debug "$tree/built/bin/slint-viewer"
mv "$tree/built/bin/slint-viewer" "$tree/out/$name"
