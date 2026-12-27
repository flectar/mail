`digicert.pem` is the mark certificate that DigiCert publishes for its own
domain, with the certificates of its issuers, as
`default._bimi.digicert.com` named it on 2026-12-23. `digicert-issuer.crl` and
`digicert-root.crl` are the lists of revoked certificates it names, from the
same day. `revoked.der` is a certificate on the first of them, from the public
log at <https://gorgon.ct.digicert.com/log>. The authority is one of those in
`src/bimi/roots`. They are public, none came with a key, and the tests check
them at a fixed time.
