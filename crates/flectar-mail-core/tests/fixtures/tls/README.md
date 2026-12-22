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
These are valid from 2020 to 2126, and the keys of the root, the
intermediate and the impostor were discarded.

`sina-dh2048.pem` holds the DHE parameters Sina's mail servers use, the
2048-bit safe prime that `net::tls::ffdhe` checks against with generator 2,
for `openssl s_server` in the key exchange's interop test. Public parameters,
not a key.
