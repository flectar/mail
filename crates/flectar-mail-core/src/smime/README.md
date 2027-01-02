# Checking a signed message

`check` verifies the signed bytes against the public key in the message.
On Windows and macOS it also asks the system about the selected certificate. Anyone
can put someone else's address in a certificate. Neither result may change
a contact, authorize a sender logo or dismiss a sender warning.

The desktop reader can fetch the original from the mail account. The check
itself runs offline, one message at a time across all windows. The reader
waits up to 30 seconds for its turn and another 30 for the check after
fetching the original. A system call still in progress keeps its turn
until it returns. The signed MIME entity is separate from the outer
headers, which can change independently. Even when [protected
headers](https://www.rfc-editor.org/rfc/rfc9788.html) occur inside the
entity, the reader leaves the outer message as received. After a match,
the reader joins the text parts, includes forwarded messages under their
own headers and lists attachment names. The raw view keeps the MIME
transfer encoding. Neither view loads remote content. Each shows up to
512 KiB of text.

## What the check accepts

- One [detached or encapsulated signature](https://www.rfc-editor.org/rfc/rfc8551.html#section-3.5)
  over `id-data` at the message root. A signature on a forwarded attachment
  can't cover the enclosing message.
- At most 32 MiB of original mail, 128 KiB per envelope header block,
  16 certificate entries in 512 KiB and 64 KiB each for a certificate
  or signer. The reader follows the message's own multipart boundaries
  before building the MIME tree. The limit of 512 parts includes the
  root and the parts inside forwarded messages, counted again after
  transfer decoding.
- The outer containers can use streamed BER. Definite lengths must use
  the shortest encoding. Constructed OCTET STRINGs need an indefinite
  length and primitive pieces. Certificates and the entire `SignerInfo`
  must use DER. This is stricter than [CMS](https://www.rfc-editor.org/rfc/rfc5652.html#section-5.3).
  For each, the decoder allows 16 nested levels and 128 entries per level.
- The [issuer and serial number](https://www.rfc-editor.org/rfc/rfc8551.html#section-2.6)
  must identify one certificate. Issuer names are compared as encoded.
  For a subject key identifier, the check
  skips identical copies and tries each distinct candidate. Only one may
  succeed. Unrelated or unreadable certificates with well-formed outer
  lengths still count against the limits but can be skipped.
- RSA PKCS#1 v1.5 or RSA-PSS with SHA-256, SHA-384 or SHA-512 and a
  2048–8192 bit modulus (rounded up to bytes). PSS requires MGF1 with
  the same digest and a salt as long as that digest. The check also
  accepts ECDSA on P-256 or P-384 with SHA-256 or SHA-384 and Ed25519
  with SHA-512. MD5 and SHA-1 are unsupported.
- When [SigningCertificateV2](https://www.rfc-editor.org/rfc/rfc5035.html#section-5.4.1)
  is present, the first entry must match the signing certificate's SHA-2
  hash and, if supplied, its issuer and serial number. The older
  `SigningCertificate` uses SHA-1 and is unsupported.
- The [address comparison](https://www.rfc-editor.org/rfc/rfc8550.html#section-3)
  checks From and Sender separately. It prefers
  `rfc822Name` and falls back to the subject's `emailAddress` when there is
  no email name in the subject alternative names. For an ASCII local part
  the reader compares [international domains as ASCII labels](https://www.rfc-editor.org/rfc/rfc9598.html#section-4)
  before formatting the address for display. It rejects mappings that
  would drop or substitute characters. A [non-ASCII local part](https://www.rfc-editor.org/rfc/rfc9598.html#section-5)
  still gives an unsupported comparison. Signing time is a claim made by
  the signer.

## Library choice

We pin [RustCrypto cms 0.3.0-rc.2](https://docs.rs/cms/0.3.0-rc.2/cms/)
for streamed BER support in `der` 0.8. The 0.2.3 line uses
[`der` 0.7](https://docs.rs/der/0.7.10/src/der/length.rs.html), whose ordinary
length decoder rejects indefinite lengths. Using 0.8 avoids rewriting
the signed message to fit a DER parser. We also pin `der` 0.8.3, `spki`
0.8.1 and `x509-cert` 0.3.2 so changes to decoding can be tested together.

The decoder and `x509-cert` read structures. We enforce
the [CMS rules](https://www.rfc-editor.org/rfc/rfc5652.html#section-5),
including [content and attribute checks](https://github.com/RustCrypto/formats/issues/2566),
and pass the signed bytes or DER attribute set to
[`ring`](https://docs.rs/ring/latest/ring/signature/). The
[`webpki` parser](https://docs.rs/crate/rustls-webpki/0.103.16/source/src/cert.rs)
requires v3 certificates. Mail also needs [its own usage checks](https://www.rfc-editor.org/rfc/rfc8550.html#section-4.4.2),
including support for a certificate with only the nonRepudiation bit set.

[OpenSSL CMS](https://docs.openssl.org/3.5/man3/CMS_verify/) also supports
RSA-PSS and ECDSA. With a suitable trust store it can build a path, enforce
[name constraints](https://docs.openssl.org/3.5/man3/X509_verify_cert/)
and [S/MIME signing purpose](https://docs.openssl.org/3.5/man1/openssl-verification-options/),
and check supplied CRLs. [OCSP](https://docs.openssl.org/3.5/man1/openssl-ocsp/)
needs a separate check. Using it in the app would add a native library to
package and update on every desktop platform, including offline Flatpak builds.

## Certificate checks

The reader checks the signature and the signer's key usages first. It
gives the system the same certificate it fingerprints. Other certificates
from the message can supply intermediate issuers. The system can skip an
unreadable extra certificate. Only the system's trust settings can
establish trust in a root. The check uses today's date, even if the signer
reports an earlier time. A date error on its own has a separate result.

On Windows, the current user's chain engine builds a
path for `emailProtection` at the time of the check, with the
[Windows strong signature policy](https://learn.microsoft.com/en-us/windows/win32/api/wincrypt/ns-wincrypt-cert_strong_sign_para).

The [chain request](https://learn.microsoft.com/en-us/windows/win32/api/wincrypt/nf-wincrypt-certgetcertificatechain)
disables issuer downloads and automatic root updates. Separate cache-only
flags cover ordinary retrieval and revocation checks for the chain through
the last intermediate. To report no revocation in local records, the
reader requires a clear chain status, a zero
[base policy error](https://learn.microsoft.com/en-us/windows/win32/api/wincrypt/nf-wincrypt-certverifycertificatechainpolicy)
and a successful revocation result for the signer. With missing or stale
status and no other errors the reader can report trust in the issuer
but says that revocation was not checked. An unknown root on its own
can mean that a public issuer is missing from this computer. The reader
reports that separately from a policy refusal.

On macOS, the reader uses the public
[S/MIME and revocation policies](https://github.com/apple-oss-distributions/Security/blob/main/trust/headers/SecPolicy.h).
Apple's [general mail policy](https://github.com/apple-oss-distributions/Security/blob/main/OSX/sec/Security/SecPolicy.c)
covers encryption too. The reader applies the signing requirement separately.
If key usage is present, macOS requires `digitalSignature` for signing.
The [trust evaluation](https://github.com/apple-oss-distributions/Security/blob/main/trust/headers/SecTrust.h)
disables network access and first requires positive revocation evidence.
If status is missing, a second offline check can establish issuer trust
or identify another error. Only the first check can confirm revocation
status. [Apple's policy](https://github.com/apple-oss-distributions/Security/blob/main/trust/trustd/SecCertificateServer.c#L905-L917)
allows an intermediate without an OCSP address to lack a response.
Windows asks for status for every certificate below the root.

On both systems the reader also requires the signed certificate hash
in `SigningCertificateV2`. A signature can match a key without identifying
one particular certificate. Additional [path restrictions](https://www.rfc-editor.org/rfc/rfc5035.html#section-5.4.1)
or embedded revocation data need separate processing, so those messages
cannot get a positive result either. A rejection or revocation still shows.

On Linux, [mail certificate validation](https://www.rfc-editor.org/rfc/rfc8550.html#section-4)
is still unavailable. The app's TLS verifier and web roots don't establish
trust for email.

The manual [S/MIME certificate checks workflow](../../../../.github/workflows/smime-certificates.yml)
exercises both system policies with fresh signed messages, including
expired, future and revoked certificates and missing status. It runs only
on GitHub-hosted Windows and macOS machines. Each test trusts its temporary
root only for that evaluation. A local listener records connections to
the URLs in the test certificates, and the workflow compares certificate
stores before and after the checks.

## Opening authenticated mail in the core

`decrypt` takes the original message and one identity selected by the
caller. The identity exposes a public certificate and a single private
operation. An implementation must bind both to the same selection and
ask for authorization only at that operation. Checking a signature never
requests a private key.

Many systems still use an older S/MIME format without the content
check by default. This step doesn't open those messages.

- The same limits on message size and headers apply. The outer MIME
  entity must carry [AuthEnvelopedData](https://www.rfc-editor.org/rfc/rfc8551.html#section-3.4)
  in base64 or binary. The CMS type decides, even without `smime-type`.
  A `.p7m` name alone on `application/octet-stream` is insufficient.
  The outer containers and encrypted content can use [streamed BER](https://www.rfc-editor.org/rfc/rfc5652.html#section-2).
  Constructed ciphertext needs an indefinite length and primitive pieces.
  Only `id-data` without originator information or attributes is accepted.
- The [recipient](https://www.rfc-editor.org/rfc/rfc5652.html#section-6.2.1)
  must match exactly one key transport entry by issuer and serial number
  or subject key identifier. Each entry uses DER. The recipient set has
  at most 1,024 entries in 512 KiB, with up to 64 KiB per entry or
  certificate. Unreadable entries with valid outer lengths still count
  toward the limits. Two matching entries stop the operation. The public key
  must use `rsaEncryption`. The nesting and RSA size limits match those
  for signatures. When present, [key usage and extended key usage](https://www.rfc-editor.org/rfc/rfc8550.html#section-4.4.4)
  must permit key encipherment and mail respectively. [Expired certificates](https://www.rfc-editor.org/rfc/rfc9787.html#section-9.2)
  can still open historical mail.
- The provider unwraps one content key with
  [RSA-OAEP](https://www.rfc-editor.org/rfc/rfc4055.html#section-4.1),
  SHA-256, MGF1 with SHA-256 and the empty label. The core accepts
  [AES-128-GCM or AES-256-GCM](https://www.rfc-editor.org/rfc/rfc5084.html#section-3.2)
  with a 12-byte nonce and an explicit 16-byte tag length. It never
  retries with another key or falls back to unauthenticated encryption.

The core releases the complete inner MIME entity only after
[authentication succeeds](https://www.rfc-editor.org/rfc/rfc5083.html#section-2).
It wipes its own buffers for the unwrapped key and plaintext on drop. A
recipient can create a new encrypted message, so a separate signature
check is necessary for any claim about the sender. Keep the decrypted
bytes in the requesting view and out of storage, indexing and logs.

### Choosing a Windows certificate

On Windows, `Core::prepare_smime_decryption` reads one original and
looks in the current user's [personal store](https://learn.microsoft.com/en-us/windows/win32/seccrypto/system-store-locations).
Only a certificate matching an envelope recipient and an address on that
account is offered. The sign-in address and approved, concrete aliases
qualify even if the outgoing server refuses to send from them. Wildcards,
pending aliases and message headers cannot add a choice. The comparison
uses the same certificate fields as for signatures and the
[ASCII form of international domains](https://www.rfc-editor.org/rfc/rfc5280.html#section-7.5).
Non-ASCII mailbox names are outside this first implementation.

If a certificate matches the message but has no address on the account,
the core returns `AccountMismatch`. That includes certificates
[without an address](https://www.rfc-editor.org/rfc/rfc8550.html#section-3).
`NotRecipient` means no usable match was found. Neither answer
establishes whom the sender intended to reach. `OriginalUnavailable`
means the message itself could not be read.

The [store](https://learn.microsoft.com/en-us/windows/win32/api/wincrypt/nf-wincrypt-certopenstore)
is read-only and includes [archived certificates](https://learn.microsoft.com/en-us/windows/win32/api/certenroll/nn-certenroll-icertpropertyarchived)
so older mail can be read after renewal. Discovery reads public certificates and
[provider information](https://learn.microsoft.com/en-us/windows/win32/api/wincrypt/ns-wincrypt-crypt_key_prov_info)
for user keys. An entry with unreadable metadata is skipped. A match
available only through a legacy provider returns `Unsupported`. The
limits are 4,096 store entries and 64 distinct choices.
The caller must show the address, dates and SHA-256 fingerprint and ask
which certificate to use, even for one match. Drop the request when
leaving the message.

`DecryptionRequest::open` consumes the choice. It checks the account and
address again and finds the exact same certificate in a newly opened
store. Only then can [Windows acquire the key](https://learn.microsoft.com/en-us/windows/win32/api/wincrypt/nf-wincrypt-cryptacquirecertificateprivatekey)
and [unwrap the content key](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptdecrypt).
Both calls require silent operation. If Windows cannot acquire the key
or needs a prompt, the core returns `Unavailable`. Other errors after
submitting encrypted bytes have the same result as a failed content check.
The private key stays with its provider.

### Opening a message in a Windows reader

**Open encrypted S/MIME message** works on one selected message in the
main window or a detached reader. It never chooses the newest message
while a conversation is loading. Only an explicit choice starts a private
operation. A single slot stays with that operation until Windows returns,
even if the reader closes or its 30-second wait ends. A new request, the
source view or leaving the message cancels the wait and drops the choice.

The [smime-type parameter](https://www.rfc-editor.org/rfc/rfc8551.html#section-3.2.2)
is optional. For an opaque part without it, the menu offers both checking
and opening where available. If the original contains SignedData, the
open command points to the signature check before looking for a key.
Both commands stop if the original declares a signature but contains
an encrypted envelope or vice versa. A suggestion to use the other
command appears only when the reader offers it.
Automated access treats an opaque message without a hint as
encrypted. A separately named document beside the message's own text
doesn't set either flag.

`DecryptionRequest::open_with` rechecks the account, message and approved
address before using the key and again after preparing the view. A stale
result is discarded. The view uses the same bounded plain text and file
names as the signature reader. It stops at another encrypted layer. A
[signature that can't be confirmed](https://www.rfc-editor.org/rfc/rfc9787.html#section-6.4)
leaves authenticated content readable with a warning. A signed attachment
makes no claim about the containing message.

The [sender comparison](https://www.rfc-editor.org/rfc/rfc8550.html#section-3)
requires a trusted issuer, a signature bound to the certificate, a single
original From listed on it, and agreement with the displayed address and
any inner From and Sender addresses. Revocation is reported separately.
The original headers stay in place. The reader shows the subject, From,
To, Cc and date inside the message even without a signature. It
[warns about a different From](https://www.rfc-editor.org/rfc/rfc9788.html#section-4.4.2).
The warning compares the [parsed addresses](https://www.rfc-editor.org/rfc/rfc9788.html#section-4.4.5)
in order, before display formatting. Equal lists with several authors
still cannot confirm a single sender.
Up to 20 recipients appear across To and Cc with a count of the rest.
Empty groups need no warning. The reader flags unreadable addresses
and omits [compatibility copies](https://www.rfc-editor.org/rfc/rfc9788.html#section-4.5.3)
only in parts marked with `hp-legacy-display=1`. A plain part without a
blank separator stays intact.

The opened text has its own view with no links, clipboard actions or raw
MIME. It never enters the ordinary message model or the original's save
buffer, so it isn't quoted in replies or forwards, saved in [drafts](https://www.rfc-editor.org/rfc/rfc9787.html#section-9.5)
or added to the index. The reader clears its properties on exit. This
doesn't guarantee erasure of copies in the graphics or accessibility
systems.

The manual certificate workflow has a separate Windows option. It
installs an expired certificate and a renewal for the same non-exportable
key on the hosted runner. It archives the old certificate and exercises the
picker in both readers. It also removes a certificate between discovery
and use and checks the personal store and user key file metadata after
cleanup.

### Testing authenticated mail

The ordinary tests open [NIST's GCM-AES128 example 2](https://csrc.nist.gov/CSRC/media/Projects/Cryptographic-Standards-and-Guidelines/documents/examples/AES_GCM.pdf)
in one piece and in a stream using the published test key.
The manual certificate workflow also creates six encrypted messages
on GitHub, each containing a signed example and addressed to two
recipients. The test selects the expired certificate, compares the
recovered bytes with the original and checks that changes to the content,
tag, nonce or wrapped key fail. OpenSSL supplies the test provider and
independent comparison.

## Preparing signed mail

`signing::sign` takes the composer's message and one selected personal
certificate. It returns the Message-ID and the recipient copy. It has no
connection to the Send command yet. The caller must authorize the From
address on that account, keep the full delivery envelope separately and
retain the signed bytes unchanged for retries. Cancellation or failure
must stop delivery. There is no unsigned retry.

The [protected headers](https://www.rfc-editor.org/rfc/rfc9788.html#section-5.2.1)
inside the signed part carry the visible fields, including From, Subject,
Date, recipients and Message-ID. Signing alone leaves these public.
The Bcc field and all its continuations are absent from both copies.
A message sent only to blind recipients keeps the builder's undisclosed
group. The body and attachments use the same seven-bit conversion as
other signed mail, before computing the digest.

The selected certificate must name the From address, be current, permit
[mail signing](https://www.rfc-editor.org/rfc/rfc8550.html#section-4.4.2)
and pass the offline system check, including revocation. A missing status
or an unavailable mail policy stops signing. This also keeps signing off
on systems without a policy implementation. A CA certificate cannot
serve as a personal identity. The provider can supply up to six issuing
certificates in order, omitting the root. Each certificate has a 64 KiB
limit. The prepared message reserves 768 KiB of the 32 MiB limit for
the signature part and wrapper.

The [detached signature](https://www.rfc-editor.org/rfc/rfc8551.html#section-3.5.3)
uses SHA-256 with RSA PKCS#1 v1.5 (2048–8192 bits) or ECDSA P-256.
The provider signs the [DER attribute set](https://www.rfc-editor.org/rfc/rfc5652.html#section-5.4)
once, with content type, content digest, signing time, the
[certificate identifier](https://www.rfc-editor.org/rfc/rfc5035.html#section-5.4.1)
and the [algorithm identifiers](https://www.rfc-editor.org/rfc/rfc6211.html#section-3.1).
It supplies no private key material to the core. There is no encryption
key preference or capability advertisement until a receiving identity
and its capabilities are known. The receiving code checks the finished
message and the exact signer certificate before the caller gets any bytes.

The manual S/MIME certificate workflow uses temporary keys on GitHub.
It checks the test provider's messages with the native mail policy and
independently with `openssl cms -verify -cades` against the temporary
root. It compares the signed bytes and changes the protected Subject
to check rejection.

### Signing with a Windows personal certificate

After authorizing the sender, call `signing::windows::certificates` off
the UI thread. It reads the current user's [personal store](https://learn.microsoft.com/en-us/windows/win32/api/wincrypt/nf-wincrypt-certopenstore)
without opening a private key. Archived certificates remain available
for reading old mail only. The list includes current CNG certificates for
that address. A [usage restriction in the store](https://learn.microsoft.com/en-us/windows/win32/api/wincrypt/nf-wincrypt-certgetenhancedkeyusage)
can rule out signing even when the certificate allows it. The same
restriction is checked again before key acquisition. Keep a selection by
its full SHA-256 fingerprint for that account and sender.

`SigningCertificate::sign` checks the sender and offline mail policy
again. It includes the [intermediate issuers](https://learn.microsoft.com/en-us/windows/win32/api/wincrypt/ns-wincrypt-cert_simple_chain)
from the accepted chain. It reopens the store for the exact certificate
and [requests its matching key](https://learn.microsoft.com/en-us/windows/win32/api/wincrypt/nf-wincrypt-cryptacquirecertificateprivatekey)
without prompting or repairing a missing association. The provider
[signs the SHA-256 digest](https://learn.microsoft.com/en-us/windows/win32/api/ncrypt/nf-ncrypt-ncryptsignhash)
once. P-256 signatures are encoded as [two DER integers](https://www.rfc-editor.org/rfc/rfc5753.html#section-7.2).
If a key requires an interactive prompt, signing stops.

Select the personal store option in the manual workflow to test
non-exportable RSA and P-256 keys on a hosted Windows runner. The trial
uses an isolated trust engine, checks the signed bytes with OpenSSL,
restricts and restores mail usage, then archives one certificate and
removes the other after selection. Both old choices must then fail.
The trial checks the certificate and key inventories again after cleanup.

## Examples

The signed bytes matched OpenSSL for all twelve signed messages from the
[RFC 9788 sample site](https://www.rfc-editor.org/rfc/rfc9788.html#appendix-C),
six detached and six encapsulated. All used definite outer lengths.
[`examples/ber.eml`](examples/ber.eml) exercises indefinite-length streaming
separately.

To repeat the byte comparison from the repository root with Bash and
OpenSSL 3, run the following in a fresh shell. `-noverify` skips certificate
path validation. OpenSSL still checks the message signature.

```bash
set -eu
FLECTAR_SMIME_SAMPLES=$(mktemp -d)
export FLECTAR_SMIME_SAMPLES
trap 'rm -rf -- "$FLECTAR_SMIME_SAMPLES"' EXIT
base=https://header-protection.cmrg.net/header-protection.maildir/new
for name in smime-{multipart,one-part}{,-complex}{,-wrapped,-injected}; do
    file="$FLECTAR_SMIME_SAMPLES/$name"
    curl --fail --silent --show-error --max-filesize 1048576 "$base/$name.eml" -o "$file.eml"
    openssl cms -verify -noverify -inform SMIME -in "$file.eml" -out "$file.mime"
done
cargo test --locked -p flectar-mail-core --lib smime::tests::rfc9788_examples_match_openssl -- --ignored
```

GitHub-hosted Ubuntu runners generated all keys and certificates for the
16 synthetic messages in [`examples/`](examples/). The following workflows
give the exact commands. Run the generation steps only on GitHub Actions.

- [OpenSSL commands](https://github.com/flectar/mail/blob/67f4cb39921d6883e13cfd462b648f38763c53c6/.github/workflows/check-smime-samples.yml)
  for `detached`, `opaque`, `ber`, `sha1`, `ecdsa` and `direct`
  ([run](https://github.com/flectar/mail/actions/runs/52805031654)).
- [OpenSSL and Python commands](https://github.com/flectar/mail/blob/249462c878e6b59b610d0f2937b19882ef603051/.github/workflows/check-smime-verification.yml)
  for `pss` and `ed25519`
  ([run](https://github.com/flectar/mail/actions/runs/52807325797)).
- [OpenSSL commands](https://github.com/flectar/mail/blob/5a0606123649f9b461c68bce495b3fbcf46f1888/.github/workflows/check-signed-examples.yml)
  for `short`, `legacy`, `cades`, `critical`, `identified`, `renewal`,
  `other` and `chain`
  ([run](https://github.com/flectar/mail/actions/runs/52821631946)).

Each generation step prints `sample-<name>` and the base64-encoded message.
Decode the second field with `base64 --decode` to preserve whitespace and
line endings. The tests need no private keys or installed roots.
