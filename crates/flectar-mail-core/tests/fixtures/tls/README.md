These certificates and the accompanying private key are public test fixtures,
never production credentials. They permit deterministic local TLS handshake
tests. `server.pem` names localhost and 127.0.0.1; `wrong-host.pem` names
wrong.example; and `proton-bridge.pem` mirrors Proton Bridge's self-signed,
CA-marked endpoint certificate. `inspection-ca.pem` stands for a root that
antivirus or company network software installs in the system store;
`inspected-server.pem` is signed by it, names localhost and 127.0.0.1, and
uses the same key as the others. The CA's own key was discarded. `gmail.pem`
names the Gmail API's hosts and Gmail's IMAP server, for a local Gmail server
that only the test process trusts. It is valid from 2020, so a machine whose
clock runs behind accepts it too. Their long expiration is intentional to avoid
time-sensitive CI.

`path-root.pem` is a root only the certificate exception tests trust, and
`path-intermediate.pem` an intermediate it issued. `path-server.pem` is
issued by that intermediate for localhost and 127.0.0.1 with the same key as
the others. `path-impostor.pem` has the intermediate's subject but another
key, and the root issued it too. `client-auth.pem` names localhost but is
only for client authentication, and `wildcard.pem` names only
`*.provider.example`. The root issued both, with the same key as the others.
`path-cross-root.pem` is a second such root, and
`path-cross-intermediate.pem` has the intermediate's subject and key but is
issued by that second root, so `path-server.pem` verifies along two paths.
These are valid from 2020 to 2126, and the keys of both roots, the
intermediate and the impostor were discarded.

The two cross fixtures were made with OpenSSL 3.5. The cross root has a P-256
key (`openssl ecparam -name prime256v1 -genkey -noout`) and is self-signed:

    openssl x509 -new -key root.key -sha256 -set_serial 0x1101 \
      -subj "/O=Flectar Test/CN=Flectar Test Cross Root" \
      -not_before 20200101000000Z -not_after 21260101000000Z \
      -extfile root.ext -out path-cross-root.pem

with `basicConstraints=critical,CA:TRUE`, `keyUsage=critical,keyCertSign,cRLSign`
and `subjectKeyIdentifier=hash` in `root.ext`. The cross intermediate takes
the public key and subject of `path-intermediate.pem`, so no new key was made
for it:

    openssl x509 -in path-intermediate.pem -noout -pubkey > intermediate.pub
    openssl x509 -new -force_pubkey intermediate.pub -sha256 -set_serial 0x1102 \
      -subj "/O=Flectar Test/CN=Flectar Test Intermediate CA" \
      -CA path-cross-root.pem -CAkey root.key \
      -not_before 20200101000000Z -not_after 21260101000000Z \
      -extfile intermediate.ext -out path-cross-intermediate.pem

with `basicConstraints=critical,CA:TRUE,pathlen:0`,
`keyUsage=critical,keyCertSign,cRLSign`, `subjectKeyIdentifier=hash` and
`authorityKeyIdentifier=keyid` in `intermediate.ext`. Both names are UTF8String
values in that order, as in `path-intermediate.pem`, since WebPKI matches an
issuer to a subject byte for byte. `root.key` was then deleted.

`sina-dh2048.pem` holds the DHE parameters Sina's mail servers use, the
2048-bit safe prime that `net::tls::ffdhe` checks against with generator 2,
for `openssl s_server` in the key exchange's interop test. Public parameters,
not a key.
