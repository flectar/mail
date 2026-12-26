# One string for html5ever's named character references

Flectar Mail reads, sanitizes and lays out HTML mail with html5ever, which
takes its table of named character references, `&amp;`, `&nbsp;` and 2,229
more, from [web_atoms](https://github.com/servo/html5ever/tree/main/web_atoms).

web_atoms 0.3.0 builds that table as a `phf` map whose keys are every name and
every prefix of one, 9,854 in all, because html5ever looks a reference up one
character at a time. Each entry holds a pointer to its key, which the dynamic
loader fills in at every start. The map was 231 KiB of memory private to each
process that used it, and 9,854 of the executable's relocations.

## Source

`crates/web_atoms` is web_atoms 0.3.0 from crates.io, checksum
`7572660c8890448ba236b7376f27e389c6a7e1c70195622faced601f855c0ada`, published
from revision `a193ea7f2492d1e51eb32955a09c241345348dba`, plus the patches
listed in `upstream.json`.

`scripts/verify-web-atoms.py` downloads the release, applies the patches and
checks that the result matches `crates/web_atoms` exactly. CI runs it and the
crate's tests.

web_atoms is licensed under MIT or Apache-2.0. Its files keep that license.

## 0001-named-entities-as-one-string.patch

The names go into one string in sorted order, with an array of where each one
ends and an array of the code points each stands for. That is 38 KiB of
read-only data, which stays shared with the executable file.
`NAMED_ENTITIES.get` keeps its signature and its answers: a name gives its
code points, a prefix of one gives `(0, 0)` and anything else gives `None`,
found by binary search. html5ever and xml5ever only call `get`, so they build
unchanged.

The patch drops the `phf` and `phf_codegen` dependencies, which nothing else
here needed, and tells cargo-machete that the generated atoms code uses
`string_cache`. Its tests rebuild the old map from the entity list and compare
every key, and every key with one more character, against it.

Remove the patch once web_atoms stops storing the names as a map of strings.
The open pull request servo/html5ever#645 replaces the map with an automaton.
