# Debian package support

The release `.deb` supports Debian 12 and 13 and Ubuntu 22.04, 24.04 and
26.04, on amd64 and arm64. `scripts/build-deb.sh` builds it on Ubuntu 22.04,
whose glibc 2.35 is the oldest it can install on.

## Signed repository

`scripts/build-apt-repo.sh` builds one repository of both architectures'
packages, signs its metadata and writes `flectar-mail.sources`, which holds
the public key too, so adding the repository takes one download and trusts
the key for this repository alone. The packages themselves don't change: APT
checks them against the checksums in the signed metadata, and the release
attaches the same files. The `stable` suite holds the latest release only.

GitHub Pages serves the metadata alone, since every update of every user would
soon use up its traffic. `mirrors.txt` beside it sends APT to GitHub Releases
for the packages, whose paths in the repository are `<tag>/<file>`, as there.
APT reads it at every update, so the packages can move without a change on any
computer. Both addresses are at the top of `scripts/build-apt-repo.sh`. A test
in `scripts/test-release.py` checks that users are given the same one. An
address that redirects `v*/` to GitHub Releases would work without
`mirrors.txt`, as `URIs: $repo_url`.

In `.github/workflows/native-platforms.yml`, the `apt-test` matrix installs
from that repository through its `.sources` file, in clean containers of every
supported release without recommended packages. It loads the display libraries,
renders PDF fixtures as an unprivileged user, draws an application frame on
X11, updates an older package and verifies removal. Publication requires the
whole matrix to pass. The RPM's matrix covers startup on Wayland.

Release tags publish the repository to GitHub Pages at
https://flectar.github.io/mail/apt/, together with the RPM repository, because
each deployment replaces the whole site. The `apt-release` job signs it with
the key and in the environment that [the RPMs](../rpm/README.md#signed-repository)
use. Pull requests and every other run use `apt-repo` instead, which signs with
a throwaway key.

`.github/workflows/publish-package-repositories.yml` refuses metadata or a
`.sources` file with any key but the release key, and packages that differ
from the release's files. It also keeps the last release's package lists under
their `by-hash` paths, for computers that read `InRelease` just before a
deployment replaced it. It needs both repositories in the run it publishes, so
it can't publish a release from before the APT repository again.

APT never fetches the key again after setup. Before replacing it, sign with
the old and the new key for a while and ask users to download
`flectar-mail.sources` once more. Otherwise their updates stop with
`NO_PUBKEY`.

To run the check locally with Docker, from the repository root, with the
packages in `target/deb` and `apt-utils` installed:

```bash
./scripts/build-apt-repo.sh target/apt-repo target/deb/*.deb
mkdir -p target/apt-test
docker run --rm \
  --mount "type=bind,source=$PWD,target=/work,readonly" \
  --mount "type=bind,source=$PWD/target/apt-test,target=/results" \
  debian:13 \
  bash /work/scripts/test-apt.sh /work/target/apt-repo /results
```

The test script changes system packages and creates a test user, so run it only
in a disposable container.

When changing supported releases, update the test matrix, `docs/install.md` and
the generated release notes together.
