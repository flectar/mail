# Contributing to Flectar Mail

Thank you for helping improve Flectar Mail. Keep changes focused, reviewable,
and safe for a mail client that handles private user data.

## Flectar Mail Sync, free for contributors

Anyone with a non-trivial contribution in the past 12 months gets a year of
Flectar Mail Sync for free: a merged pull request, a meaningful translation
on Weblate, or a valid security report. The maintainers decide what counts
as non-trivial. Email [hello@flectar.com](mailto:hello@flectar.com) with a
link to your contribution, and you'll get a code to enter in Flectar Mail
under Settings → Sync → Redeem a code. The year covers all your devices and
starts after any trial or paid time you have left. Contribute again for
another year.

## Before starting

- Search existing issues and pull requests before opening a duplicate.
- Open an issue before substantial features, architecture changes, new
  dependencies, protocol changes, or user-visible licensing changes.
- Never submit real mailbox contents, credentials, OAuth tokens, signing
  material, or personal fixture data. Use reserved `.example` domains.

## Translations

Translate the application through [Weblate](https://translate.flectar.com/).
Translations come with the same
[additional permissions](LICENSING.md#additional-permissions) as code, and
Weblate asks you to accept them before you translate.
Weblate owns the catalogs in `lang/*/LC_MESSAGES/` and sends them back as pull
requests, so other pull requests must not edit them. When a change adds, edits
or moves translatable strings in `.slint` files, run
`scripts/update-translation-template.sh` (it needs `slint-tr-extractor` 1.19.0)
and commit only `lang/flectar-mail.pot`. Weblate merges the template into every
language after the change reaches `main`. Releases require complete Spanish and
Russian translations, which `scripts/check-translation-completeness.sh es ru`
checks.

When translating in Weblate, keep the braces and the characters inside
placeholders. `{}` takes the next value. `{0}` and `{1}` identify values
you can reorder, and `{n}` is the count. For example, in `{0} and {n} more`,
`{0}` lists the senders already shown and `{n}` counts the remaining senders.
Translate each plural form naturally. For Arabic, check zero, one and two
first. For larger counts, the last two digits determine the form. Use
“few” for 03–10, “many” for 11–99 and “other” for 00–02. For example,
102 uses “other” and 103 uses “few”.

In the composer, **direction** controls how a paragraph reads and
**alignment** controls where it sits. “Align left” always means the
physical left edge, including in Arabic. Keep placeholders in logical
reading order and let the app handle direction around names, addresses
and filenames. Avoid inserting invisible direction controls in translations.

README translations are maintained directly in this repository:

- Use [README.md](README.md) as the source and add
  `docs/readme/README.<locale>.md`, following
  [Spanish](docs/readme/README.es.md) or
  [Simplified Chinese](docs/readme/README.zh_Hans.md).
- Translate the complete document, including image alternative text, while
  preserving link destinations, commands, filenames, and technical identifiers.
  Resolve relative links from `docs/readme/`: use `../../resources/` for images,
  `../../README.md` for English, and sibling filenames for other translations.
- Add the language's native name to the language selector in every README
  translation and in the English README. Highlight each file's own language.
- Keep the same sections and shared screenshots. When updating documentation,
  update translations where possible and note any remaining gaps in the pull
  request.

## Accessibility and security

Read [ACCESSIBILITY.md](ACCESSIBILITY.md) when changing the interface or
reporting an accessibility barrier. Report vulnerabilities privately using
[SECURITY.md](SECURITY.md), rather than opening a public issue.

## Platform code

Shared code selects platform behaviour with capability aliases such as
`mobile`, `desktop` and `linux_desktop`, not operating-system names. Only the
platform layer names a mobile operating system. Read
[Platform architecture](platform/README.md) before changing platform-specific
code or proposing a new platform; new platforms start as community-maintained
ports.

## Contribution licensing

Contributions are licensed under the same license that applies to the files
being changed, usually `AGPL-3.0-only`. By submitting a contribution to files
under the AGPL, you give it the two
[additional permissions](LICENSING.md#additional-permissions) in
`LICENSING.md`, which let the iPhone and iPad app be offered through Apple's App
Store and TestFlight. Contributors retain copyright and must have the right to
submit their work under those terms. If an employer or
another organization owns your work, obtain its authorization before
contributing.

## Pull requests

- Keep one logical change per pull request.
- Explain the problem, the chosen solution, tests, and user-visible effects.
- Add or update tests for behavior changes.
- Disclose material use of generative tools. You remain responsible for every
  submitted line and for confirming that generated material has valid
  provenance and compatible licensing.
- Preserve third-party copyright and license notices.
- Do not add dependencies or copied assets without documenting their source,
  version, license, and required notices.
- After a dependency change, run `scripts/update-flatpak-cargo-sources.py`:
  the Flatpak builds offline from the crates that file lists.

## Local validation

Run the checks relevant to your change:

```bash
cargo fmt --all -- --check
python3 scripts/check-platform-gates.py
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
slint-viewer --check .
```

CI runs the tests with [cargo-nextest](https://nexte.st/), which gives each
test a process of its own. To run them the same way, use
`cargo nextest run --workspace --all-targets --locked`.

Development and test builds give the workspace crates line tables only, enough
for file and line numbers in a panic backtrace. Dependencies, including the
patched crates under `crates/`, get no debug info, so their frames show a
function name without a file or line. For a debugger session, build with
`--profile debugging`, for example `cargo build --profile debugging --bin
flectar-mail` or `cargo test --profile debugging -p flectar-mail-core`. Its
output goes to `target/debugging`. Cargo's own `--profile debug` doesn't give
full debug info here.

UI changes must be rendered and inspected in light and dark themes. Responsive
changes must also be checked at the documented phone and tablet preview sizes.
Use fictional data in screenshots.

Icon sources, generation and sizing are documented in
[Lucide icons](ui/icons/lucide/README.md).

## Licensing of accepted contributions

Accepted contributions are published as part of Flectar Mail under
`AGPL-3.0-only` with the additional permissions in `LICENSING.md`, unless a file
is explicitly identified as third-party material under another compatible
license.
