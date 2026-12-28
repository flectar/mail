# Stand-ins for HarmonyOS's system libraries

Empty libraries that let the unit tests and the lint of `platform/ohos/backend` link on this
computer. Only the linker needs them, the test program doesn't load them. There is one
library per `#[link]` block of `ffi.rs` and `asset.rs`. A new block needs one more, made with
`cc -shared -o libNAME.so -x c /dev/null` (with a function in it if the linker complains).

From a worktree of flectar/mail, through the shared runner:

    N=~/.cache/flectar-scratch/tools/ohos-ndk-stub
    ~/.cache/flectar-scratch/tools/app-build-runner.sh "$PWD" /tmp/ohos.log \
      "bash -c 'touch build.rs crates/flectar-mail-core/build.rs platform/ohos/backend/src/lib.rs && OHOS_SDK_NATIVE=$N cargo test --manifest-path platform/ohos/Cargo.toml -p slint-ohos-backend --lib --locked'" \
      "bash -c 'touch build.rs crates/flectar-mail-core/build.rs platform/ohos/backend/src/lib.rs && OHOS_SDK_NATIVE=$N cargo clippy --manifest-path platform/ohos/Cargo.toml -p slint-ohos-backend --lib --locked -- -D warnings'"

This says nothing about a real device. The app itself is built by hand with the HarmonyOS SDK,
which isn't here, and no pull request or release builds it.
