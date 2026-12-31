#!/usr/bin/env bash
# Lints every target of the workspace. Arguments go to each cargo clippy.
#
# The app and the core with their own tests need up to 12 GB each, so they come
# first and one at a time. No program in tests/ needs more than 4 GB, so three
# of them compile side by side after that. The profile makes the first command
# lint the tests too. It is the same as dev, so nothing compiles twice.
set -euo pipefail
cargo clippy --workspace --lib --bins --profile test --locked "$@" -- -D warnings
cargo clippy --workspace --all-targets --locked --jobs 3 "$@" -- -D warnings
