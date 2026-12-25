# Slint compiler patches

Slint compiles `ui/app.slint` to Rust. In the code that 1.19 writes, each
`unwrap()` has a panic location of its own and each bundled translation is a
string of its own. Both end up as tables of addresses in the executable, which
is position independent, so the dynamic loader writes every address at each
start. On Linux and Android the pages it writes are private memory of the
process, whether anything reads them or not.

The code also builds each component on the stack before it moves to the heap.
Large parts of the window take a stack frame of up to 1 MiB, and the pages
stay with the main thread after the function returns.

The fixes for both are merged in Slint, but no release has them yet.

## Sources and adaptation

`crates/i-slint-compiler` and `crates/slint` are the published 1.19.1 archives,
revision `5d235f5fbf237c74d18c1c6af4dd1821fe46acd0`, without their tests, the
compiler's benchmarks and the agent skills of `slint`. `crates/vtable` is the
published 0.5.1 archive that Slint 1.19 uses, revision
`e436f546f71481d786cbc2a74316b1be1ef678c1`. Except for the ones for the
dependency scanner, for literals, for fingers on a scroll bar, for the last
reference, for filling components in place, for the smaller code around
components and for bindings when they are first read, the patches are the
upstream changes, moved to these releases.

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

`0005-reference-count-layout.patch` computes the size of a component's
allocation in one place, for allocating and for freeing it
([Slint #15146](https://github.com/slint-ui/slint/pull/15146)). The next patch
builds on it.

`0006-components-built-in-place.patch` allocates a component before it is
built, so the compiler can write it to the heap at once
([Slint #14996](https://github.com/slint-ui/slint/pull/14996)). The version of
`vtable` stays 0.5.1.

`0007-compare-with-literals.patch` reads a text literal where it is when a
string is compared with it or gets it appended. Otherwise a `SharedString` is
made of it each time, which allocates memory. The app makes about 15,000 such
comparisons at each start.

`0008-scroll-bar-length.patch` shows the length of a scroll bar's thumb at
once. It eased to it for 150 ms, which redrew the window for that long after
each message that opened
([Slint #14841](https://github.com/slint-ui/slint/pull/14841)).

`0009-scroll-bar-leaves-fingers.patch` lets a finger that comes down on a
scroll bar scroll what lies under the bar, as it does beside it. The bar took
the finger for a mouse and moved its thumb along, so at the right side of a
phone's screen a page went the wrong way. A mouse still drags the thumb. Only
the bar of the `fluent` style, the one the app is built with, has the change.

`0050-end-of-the-last-reference.patch` puts the code that drops a component
after its last reference is gone into one function, as the standard library
does for `Arc`. The places that let go of a reference only count down and call
it. Rust 1.101 copied that code into about 38,800 of them, while 1.100 called a
shared function on its own.

`0051-components-filled-in-place.patch` finishes what `0006` began. That one
leaves it to the optimizer to write a component to the heap at once, and in the
app's release builds it still built the large ones on the stack and copied them.
Now the generated code fills each component through a pointer to its final
place, one field at a time, and does the same for the components in it.

`0052-smaller-code-around-components.patch` moves a reference to a component
into the reference to one of its parts, which counted up for a copy and down for
the original. It hands a component to the functions that install its bindings
as two pointers, and uses the component's one function table when its items are
taken away, where the code kept a second table. Its part in Slint's core is
`patches/slint-core/0050-bindings-through-one-call.patch`, so the two go
together.

`0053-bindings-when-first-read.patch` writes one function per component that
creates any of its bindings by number. A component starts with a pointer to that
function, and its properties are marked from a table of their distances, which
has no addresses for the loader to write. A binding for a property of a global
or of a parent is still created at once. Its part in Slint's core is
`patches/slint-core/0052-bindings-when-first-read.patch`, so the two go
together.

`Cargo.toml.orig` is kept unchanged for provenance. The application lockfiles
resolve the patched crates, so the standalone lockfiles of `slint` and its
compiler are omitted. The one of `vtable` stays for its tests, which CI runs.

`0040-visit-items-without-children.patch` backports the generated code's part of
Slint's `f4f183a949c9943d5ec586daf449d993ce29b80b`: an item without children,
as most are, is left before its component is looked up. The core's part is
`0040-visit-items-without-cloning.patch` of `patches/slint-core`. The parts for
C++ and the interpreter are left out.

## Verification and removal

```sh
python3 scripts/verify-slint-compiler.py
```

The verifier downloads the checksum-pinned archives, checks their revision,
applies the patches, and compares every file with the vendored crates. It also
checks that the root, Android and OpenHarmony workspaces patch the crates and
that their lockfiles resolve them locally.

Slint 1.20 has all of these changes but the ones for literals, for fingers, for
the last reference, for filling components in place, for the smaller code around
components and for bindings when they are first read. The one for literals isn't
worth the vendored crates by itself. The one for fingers keeps
`i-slint-compiler` here until Slint's own bar leaves them to the content. The
one for the last reference is in `vtable` alone and keeps that crate here until
a release of it has the change. The last three only save memory, and don't have
to outlive the others. Once all are there, remove the vendored crates, this
directory, `0011-translations-as-ranges.patch`,
`0050-bindings-through-one-call.patch` and `0052-bindings-when-first-read.patch`
of `patches/slint-core`, the three manifest patches, the root workspace
Slint 1.20 has all of these changes but the ones for literals and for fingers.
The one for literals isn't worth the vendored crates by itself. The one for
fingers keeps `i-slint-compiler` here until Slint's own bar leaves them to the
content. When Flectar Mail moves to a release that does, remove the vendored
crates, this directory, `0011-translations-as-ranges.patch` and
`0040-visit-items-without-cloning.patch` of `patches/slint-core`, the three manifest patches, the root workspace
exclusions, the `.gitignore` and `.gitattributes` entries, the verifier, its CI
step, and its paragraph in `THIRD_PARTY_NOTICES.md`. Then update the three
lockfiles and `packaging/flatpak/cargo-sources.json`.
