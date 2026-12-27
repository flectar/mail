# A proxy, TLS settings, uncompressed responses, null removals, one crypto library, capability fields, existing ids, the reasons of refusals and sessions read elsewhere for jmap-client

Flectar Mail sends its JMAP requests through its own HTTP client, which goes
through the proxy chosen in Settings (Mail #250). jmap-client 0.4.2 builds a
new HTTP client for every request it sends itself and has no way to give them
a proxy. Flectar Mail relies on it for two requests, the session request when
an account connects and the event source that pushes new mail, so both would
connect straight to the server, past the proxy.

Those HTTP clients also check certificates with reqwest's own verifier, while
every other connection of the app checks them as mail connections do
(`net::tls` in the core). On Android only the app's checks work, so JMAP
servers would be unreachable there.

They would also ask for compressed responses. The core's Gmail API client
turns on reqwest's gzip feature, and Cargo turns a feature on for every crate
that uses the same reqwest, so each HTTP client the crate builds would ask for
gzip and unpack what comes. The crate reads responses whole with no size
limit, and a small compressed response can unpack into a far larger one.

To take a keyword or a mailbox off an Email, the crate's `Email/set` patch
sets `keywords/<keyword>` or `mailboxIds/<id>` to false. RFC 8620 removes a
key with null, and RFC 8621 allows only true as their value, so Cyrus, and
with it Fastmail, refuses the whole update as `invalidProperties`. Marking a
message unread, unstarring it, taking a label off, and filing sent mail in
Sent would all fail there. The fix was proposed upstream in
stalwartlabs/jmap-client#18, which was closed unmerged, and 0.4.5 still sends
false.

The crate always turns on reqwest's `rustls` feature, which builds aws-lc as
reqwest's crypto library, also when the crate's `ring` feature chose ring for
rustls. Every HTTP client of Flectar Mail gets the app's rustls
configuration, which uses ring, so aws-lc would be compiled and linked into
the app without ever running.

The crate reads each capability of a session into an untagged enum. One it
doesn't model, such as the contacts capability of RFC 9610, matches the
variant for a capability with no fields and loses its own. Flectar Mail reads
that capability's `mayCreateAddressBook` to offer a new address book only
where the server allows one.

A server that takes only one Email with a Message-ID refuses a second with
`alreadyExists` and names the first in `existingId` (RFC 8621 section 4.8).
The crate drops that id. Flectar Mail needs it to tell whether the draft's own
earlier version is in the way of the new one, or another Email that removing
the version wouldn't help with.

A server that refuses a whole request says why in a problem details object
(RFC 8620 section 3.6.1). The crate reads it only when the Content-Type is
exactly `application/problem+json`. Cyrus adds `; charset=utf-8`, so its
refusals would show an HTTP status and no reason, and Flectar Mail couldn't
tell one limit from another. The crate also takes the status from the object
alone, which may leave it out (RFC 9457 section 3.1.2), and turns an object it
can't read into a parse error without a status. A rejected sign-in then
wouldn't be known as one.

The crate asks for the session itself, always at `/.well-known/jmap`, which
most servers redirect, and over a connection it then closes. Flectar Mail
remembers where an account's session was, and asks there over the connection
its other requests go on to use. The crate can't make a client of a session
it didn't ask for.

## Sources and adaptation

`crates/jmap-client` is the published 0.4.2 archive, revision
`aaed913153c4eb1b9a47a0a65311d4203b147109`, plus nine patches, which are ours.
`0001-proxy.patch` adds `ClientBuilder::proxy`, keeps the proxy in the
`Client`, and gives it to every HTTP client the crate builds: the session
request, `send`, `refresh_session`, blob upload and download, and the event
source. `0002-tls.patch` adds `ClientBuilder::tls_config` the same way, for a
rustls configuration reqwest then uses as it is, when the crate is built with
rustls. Without them, the requests are built as before. `0003-no-gzip.patch`
makes every HTTP client the crate builds take responses as the server sends
them, with reqwest's `no_gzip`, which works whether the gzip feature is on or
not. `0004-null-removals.patch` sends null for a keyword or mailbox the
patch removes, and true, as before, for one it adds.
`0005-crypto-provider.patch` builds reqwest with `rustls-no-provider`, and
moves reqwest's `rustls` feature to the crate's `aws_lc_rs` feature, so the
default features build what they did and a build with `ring` has one crypto
library. `0006-unknown-capabilities.patch` lets the variant for a
capability with no fields take only an empty object, so a capability with
fields the crate doesn't model comes through as `Capabilities::Other`, with
them. `0007-existing-id.patch` keeps the `existingId` of a refused object.
`0008-problem-details.patch` compares the media type alone, without its
parameters and in any case (RFC 9110 section 8.3.1), and takes the status from
the response, also when the object can't be read. `0009-open-session.patch`
splits `ClientBuilder::connect` in two: `ClientBuilder::open` makes the client
of a session, and `ClientBuilder::headers` gives the headers to ask for one
with. The latest release, 0.4.5, still needs all nine.

The standalone lockfile is omitted, and the application lockfiles resolve the
patched crate.

## Verification and removal

```sh
python3 scripts/verify-jmap-client.py
```

The verifier downloads the checksum-pinned archive, checks its revision,
applies the patches in order, and compares every file with the vendored
crate. It also checks that the root, Android and OpenHarmony workspaces patch
the crate and that their lockfiles resolve it locally.

When a jmap-client release lets callers choose the proxy, the TLS
configuration and whether responses come compressed, removes keywords and
mailboxes with null, builds without aws-lc when ring is chosen, keeps the
fields of capabilities it doesn't model, gives the `existingId` of a refused
object, reads problem details whatever parameters their Content-Type has,
keeps the response's status with them, and makes a client of a session the
caller read, remove the vendored crate, this
directory, the three manifest patches, the root workspace exclusion, the
`.gitignore` and `.gitattributes` entries, the verifier, its CI step, and its
paragraph in
`THIRD_PARTY_NOTICES.md`. Then update the three lockfiles and
`packaging/flatpak/cargo-sources.json`.
