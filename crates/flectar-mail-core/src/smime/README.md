# Checking a signed message

`check` answers one question. Does the signature cover these bytes under
the public key supplied with the message? Anyone can put someone else's
address in a certificate. A match must never grant trust, change a contact,
authorize a sender logo or dismiss a sender warning.

The desktop reader can fetch the original from the mail account. The check
itself runs offline. It returns the signed MIME entity separately from the
outer headers, which can change independently. Even when [protected
headers](https://www.rfc-editor.org/rfc/rfc9788.html) occur inside the
entity, the reader leaves the outer message as received.

## What the check accepts

- One [detached or encapsulated signature](https://www.rfc-editor.org/rfc/rfc8551.html#section-3.5)
  over `id-data` at the message root. A signature on a forwarded attachment
  can't cover the enclosing message.
- At most 32 MiB of original mail, 128 KiB per parsed header block, 16
  certificates in 512 KiB and 64 KiB each for a certificate or signer.
  Exactly one certificate must match the signer identifier.
- RSA PKCS#1 v1.5 or standard RSA-PSS parameters with SHA-256, SHA-384 or
  SHA-512, ECDSA P-256 with SHA-256, ECDSA P-384 with SHA-384, or Ed25519
  with SHA-512. MD5, SHA-1 and ESS signing certificate attributes return
  an unsupported result.
- The [address comparison](https://www.rfc-editor.org/rfc/rfc8550.html#section-3)
  covers ASCII mailboxes in From and Sender separately. It prefers
  `rfc822Name` and falls back to the subject's `emailAddress` when there is
  no such name. Signing time is a claim made by the signer.

## Library choice

We pin [RustCrypto cms 0.3.0-rc.2](https://docs.rs/cms/0.3.0-rc.2/cms/)
for streamed BER support in `der` 0.8. The 0.2.3 line uses
[`der` 0.7](https://docs.rs/der/0.7.10/src/der/length.rs.html), whose ordinary
length decoder rejects indefinite lengths. Using 0.8 avoids rewriting
the signed message to fit a DER parser.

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

This implementation has **no path validation, name constraint checks, CRL
or OCSP checks**. The app's TLS verifier and web roots don't establish trust
for email. [Certificate validation](https://www.rfc-editor.org/rfc/rfc8550.html#section-4)
requires a separate decision about mail trust on each system.

## Examples

The signed bytes matched OpenSSL for all twelve signed messages from the
[RFC 9788 sample site](https://www.rfc-editor.org/rfc/rfc9788.html#appendix-C),
six detached and six encapsulated. All used definite outer lengths.
[`examples/ber.eml`](examples/ber.eml) exercises indefinite-length streaming
separately. The examples here are synthetic. Preserve their whitespace and
line endings. The tests need no private keys or installed roots.
