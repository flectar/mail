# Memory that Windows keeps for checking certificates

Windows checks a certificate with a chain engine, which reads the system's
certificate stores and keeps what it learned. When a caller passes none, as
rustls-platform-verifier 0.7.1 does, Windows makes one for the process and
never frees it. On Windows Server 2025 the app's private memory grew by 2.6 MB
with the first encrypted connection and stayed there. An engine of our own
takes 14 to 39 ms to make, and freeing it brings that memory back. On the same
system the check that makes the engine again takes 12 to 13 ms, and one that
finds it there less than 1 ms (medians of 20 checks each).

## Sources and adaptation

`crates/rustls-platform-verifier` is the published 0.7.1 archive, revision
`252e25161a91af476cbea620e29d277592d27ec7`, plus two patches, which are ours.

`0001-release-the-chain-engine.patch` changes `src/verification/windows.rs`
alone. The verifier makes an engine for a check, and checks at the same time
share it. `Verifier::release_system_engine` lets go of it, and a check that
runs then keeps it until its end. If Windows makes none, the check uses the
process's own as before. The app calls it a minute after a check
(`crates/flectar-mail-core/src/net/tls/windows.rs`), once and without a timer
while there is nothing to free. Later connections mostly resume a TLS session,
which checks no certificate.

`0002-dependency-scanner.patch` lists the dependencies that `cargo machete`
doesn't see in use.

## Why it decides as Windows' own engine

[`CertGetCertificateChain`](https://learn.microsoft.com/windows/win32/api/wincrypt/nf-wincrypt-certgetcertificatechain)
takes the current user's engine, `HCCE_CURRENT_USER`, when it gets none. Ours
is made from a
[`CERT_CHAIN_ENGINE_CONFIG`](https://learn.microsoft.com/windows/win32/api/wincrypt/ns-wincrypt-cert_chain_engine_config)
with only its size set. By that page, this means:

- The roots are the system store "Root", as `hRestrictedRoot` is null. It is
  the current user's, as `CERT_CHAIN_USE_LOCAL_MACHINE_STORE` isn't set.
  Further certificates and trust lists come from the stores "CA", "My" and
  "Trust", and nothing is added or left out.
- `hExclusiveRoot` and `hExclusiveTrustedPeople` are null, so the system's
  roots aren't replaced.
- Time limit, cache size and the check for cycles are the defaults, and
  Windows may fetch missing certificates.

What a check asks for, such as revocation and the time limit, comes with each
call and is unchanged.

Microsoft doesn't say when an engine notices a change in the stores, so this
was measured on Windows Server 2025, with a root that was added and removed and
a certificate that was distrusted and trusted again. The process's own engine
decided by each change at once. So did a new engine of ours, each time as the
process's own. One of ours that lived on noticed none of them within 65
seconds. So a check never takes an engine older than a minute. A certificate
that was installed, removed or distrusted counts after a minute at the latest,
also while checks follow each other all the time.

The archive's lockfile is kept, so its tests run with `--locked`.

## Verification and removal

```sh
python3 scripts/verify-rustls-platform-verifier.py
cargo test --manifest-path crates/rustls-platform-verifier/Cargo.toml --lib --locked
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patch, and compares every file with the vendored crate. It also
checks that the root, Android and OpenHarmony workspaces patch the crate and
that their lockfiles resolve it locally. The patch's own tests run on Windows
only.

When a rustls-platform-verifier release frees its engine or takes one from the
caller, remove the vendored crate, this directory, the manifest patches, the
root workspace exclusion, the `.gitattributes` entry, the verifier, its CI
steps, and its paragraph in `THIRD_PARTY_NOTICES.md`. Then update the three
lockfiles and `packaging/flatpak/cargo-sources.json`.
