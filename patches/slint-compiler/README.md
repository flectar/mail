# Slint compiler patches

Slint compiles `ui/app.slint` to Rust. In the code that 1.19 writes, each
`unwrap()` has a panic location of its own and each bundled translation is a
string of its own. Both end up as tables of addresses in the executable, which
is position independent, so the dynamic loader writes every address at each
start. On Linux and Android the pages it writes are private memory of the
process, whether anything reads them or not.

The fixes are merged in Slint, but no release has them yet.

## Sources and adaptation

`crates/i-slint-compiler` and `crates/slint` are the published 1.19.1 archives,
revision `5d235f5fbf237c74d18c1c6af4dd1821fe46acd0`, without their tests, the
compiler's benchmarks and the agent skills of `slint`. Except for the last one,
the patches are the upstream changes, moved to 1.19.1.

`0001-shared-unwrap-location.patch` unwraps through one function, so that all
these panics share one location
([Slint #15134](https://github.com/slint-ui/slint/pull/15134)).

`0002-translations-as-ranges.patch` puts all translations in one string, and
the tables hold ranges into it instead of pointers
([Slint #15133](https://github.com/slint-ui/slint/pull/15133)). Its part in
Slint's core is `patches/slint-core/0011-translations-as-ranges.patch`, so the
two go together. The part in Slint's interpreter is left out, as nothing here
uses it.

`0003-remaining-panic-locations.patch` does the same as the first for layout
caches and for the parts of the interface that are created on demand
([Slint #15201](https://github.com/slint-ui/slint/pull/15201)).

`0004-dependency-scanner.patch` lists the dependencies that only the tests or
features the app doesn't use need, so `cargo machete` can scan the crates.

`Cargo.toml.orig` is kept unchanged for provenance. The standalone lockfiles
are omitted, and the application lockfiles resolve the patched crates.

## Verification and removal

```sh
python3 scripts/verify-slint-compiler.py
```

The verifier downloads the checksum-pinned archives, checks their revision,
applies the patches, and compares every file with the vendored crates. It also
checks that the root, Android and OpenHarmony workspaces patch the crates and
that their lockfiles resolve them locally.

Slint 1.20 has all of these changes. When Flectar Mail moves to it, remove the
vendored crates, this directory, `0011-translations-as-ranges.patch` of
`patches/slint-core`, the three manifest patches, the root workspace
exclusions, the `.gitignore` and `.gitattributes` entries, the verifier, its CI
step, and its paragraph in `THIRD_PARTY_NOTICES.md`. Then update the three
lockfiles and `packaging/flatpak/cargo-sources.json`.
