#!/usr/bin/env bash
# build-apt-repo.sh OUT_DIR DEB...
#
# Builds the APT repository of the Debian packages in OUT_DIR, with signed
# metadata and a .sources file that holds the public key. The packages stay the
# files the release attaches: APT checks them against the checksums in the
# signed metadata. GitHub Pages serves the metadata alone: mirrors.txt sends APT
# to GitHub Releases for the packages, whose paths here end like their addresses
# there (apt-transport-mirror(1), since apt 1.6).
#
# The key is APT_SIGNING_KEY, an ASCII-armored private key, with its
# passphrase in APT_SIGNING_PASSPHRASE. Only release tags pass them, from the
# rpm-release environment (resources/debian/README.md). Without a key, as in
# pull requests, a throwaway key signs instead, so every run checks signing,
# the repository and signed installs the same way. FLECTAR_REQUIRE_SIGNING_KEY=1,
# set for release tags, refuses to fall back.
set -euo pipefail

if (($# < 2)); then
  echo "Usage: $0 OUT_DIR DEB..." >&2
  exit 2
fi
out=$1
shift
repo_url=${FLECTAR_APT_REPO_URL:-https://flectar.github.io/mail/apt}
packages_url=${FLECTAR_APT_PACKAGES_URL:-https://github.com/flectar/mail/releases/download}
suite=stable
component=main

work=$(mktemp -d)
GNUPGHOME="$work/gnupg"
export GNUPGHOME
mkdir -m 700 "$GNUPGHOME"
trap 'rm -rf "$work"' EXIT
passphrase_file="$work/passphrase"
if [[ -n "${APT_SIGNING_KEY:-}" ]]; then
  gpg --batch --quiet --import <<<"$APT_SIGNING_KEY"
  printf '%s' "${APT_SIGNING_PASSPHRASE:-}" >"$passphrase_file"
elif [[ "${FLECTAR_REQUIRE_SIGNING_KEY:-0}" == 1 ]]; then
  echo "APT_SIGNING_KEY is required to sign a release." >&2
  exit 1
else
  echo "::notice::No APT signing key; signing with a throwaway key."
  head -c 32 /dev/urandom | base64 >"$passphrase_file"
  gpg --batch --quiet --pinentry-mode loopback --passphrase-file "$passphrase_file" \
    --quick-gen-key "Flectar Mail throwaway test key <noreply@flectar.com>" rsa4096 sign 7d
fi
fingerprint=$(gpg --batch --list-secret-keys --with-colons | awk -F: '/^fpr:/ {print $10; exit}')

rm -rf "$out"
architectures=()
for package in "$@"; do
  # The names scripts/prepare-release.py gives the release and its files.
  version=$(dpkg-deb --field "$package" Version)
  version=${version/\~/-}
  architecture=$(dpkg-deb --field "$package" Architecture)
  case $architecture in
    amd64) name="flectar-mail-$version-linux-x64.deb" ;;
    arm64) name="flectar-mail-$version-linux-arm64.deb" ;;
    *)
      echo "Unsupported architecture: $architecture" >&2
      exit 1
      ;;
  esac
  index="dists/$suite/$component/binary-$architecture"
  mkdir -p "$out/$index"
  install -Dm0644 "$package" "$out/v$version/$name"
  # Paths in the index are relative to the repository, so this runs from there.
  (cd "$out" && apt-ftparchive packages "v$version/$name" >"$index/Packages")
  architectures+=("$architecture")
done

cd "$out"
# By-hash paths keep the package lists of the last release reachable while a
# deployment replaces them. SHA256 alone, so there is one such path for each.
# No Valid-Until: the repository has to outlast the time between releases.
apt-ftparchive \
  -o APT::FTPArchive::Release::Origin="Flectar Mail" \
  -o APT::FTPArchive::Release::Label="Flectar Mail" \
  -o APT::FTPArchive::Release::Suite="$suite" \
  -o APT::FTPArchive::Release::Codename="$suite" \
  -o APT::FTPArchive::Release::Architectures="${architectures[*]}" \
  -o APT::FTPArchive::Release::Components="$component" \
  -o APT::FTPArchive::Release::Acquire-By-Hash=yes \
  -o APT::FTPArchive::DoByHash=true \
  -o APT::FTPArchive::MD5=false \
  -o APT::FTPArchive::SHA1=false \
  -o APT::FTPArchive::SHA512=false \
  release "dists/$suite" >"$work/Release"
install -m0644 "$work/Release" "dists/$suite/Release"
sign() {
  gpg --batch --pinentry-mode loopback --passphrase-file "$passphrase_file" \
    --local-user "$fingerprint" --digest-algo SHA512 "$@" "dists/$suite/Release"
}
sign --clearsign --output "dists/$suite/InRelease"
sign --armor --detach-sign --output "dists/$suite/Release.gpg"

# Check the metadata against the exported key alone, as APT does.
gpg --batch --armor --export "$fingerprint" >"$work/flectar-mail.asc"
gpg --batch --dearmor --output "$work/flectar-mail.gpg" "$work/flectar-mail.asc"
gpgv --keyring "$work/flectar-mail.gpg" "dists/$suite/InRelease"
gpgv --keyring "$work/flectar-mail.gpg" "dists/$suite/Release.gpg" "dists/$suite/Release"

# A tab separates an address from what APT may fetch there. Nala tries them in
# order for the packages, so theirs comes first.
printf '%s/\ttype:%s\n' "$packages_url" deb "$repo_url" index >mirrors.txt
# The key goes inside the .sources file, where a blank line is a dot, so one
# download adds the repository and trusts the key for it alone. Computers that
# also install i386 packages, as Steam and Wine do, would otherwise get a
# notice at every update that this repository has none.
{
  cat <<EOF
Types: deb
URIs: mirror+$repo_url/mirrors.txt
Suites: $suite
Components: $component
Architectures-Remove: i386
Signed-By:
EOF
  sed -e 's/^$/./' -e 's/^/ /' "$work/flectar-mail.asc"
} >flectar-mail.sources
printf 'Built the repository in %s, signed by %s\n' "$out" "$fingerprint"
