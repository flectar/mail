//! A fake Exchange server for tests: HTTPS with the test certificate, on
//! HTTP/1.1, signing connections in with NTLM as IIS does with Extended
//! Protection, requests with a Kerberos ticket from a test KDC, or with
//! Basic or a Bearer token, and Negotiate tokens as a test scripts them.
//! An answer may come in parts over time, as streaming notifications do.

use super::ntlm::server::{
    SignedIn, WINDOWS_FLAGS, challenge_message, message_type, verify, windows_target_info,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use md5::{Digest as _, Md5};
use negotiate_auth::testing::TestKdc;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use sha2::{Digest as _, Sha256};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

pub(crate) const CERT: &str = crate::sieve::test_server::CERT;
const KEY: &str = include_str!("../../tests/fixtures/tls/server-key.pem");

/// An ErrorServerBusy fault in the shape EWS sends, with its back-off
/// hint.
pub(crate) const SERVER_BUSY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/">
  <s:Body>
    <s:Fault>
      <faultcode xmlns:a="http://schemas.microsoft.com/exchange/services/2006/types">a:ErrorServerBusy</faultcode>
      <faultstring xml:lang="en-US">The server cannot service this request right now. Try again later.</faultstring>
      <detail>
        <e:ResponseCode xmlns:e="http://schemas.microsoft.com/exchange/services/2006/errors">ErrorServerBusy</e:ResponseCode>
        <e:Message xmlns:e="http://schemas.microsoft.com/exchange/services/2006/errors">The server cannot service this request right now. Try again later.</e:Message>
        <t:MessageXml xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types">
          <t:Value Name="BackOffMilliseconds">297749</t:Value>
        </t:MessageXml>
      </detail>
    </s:Fault>
  </s:Body>
</s:Envelope>"#;

/// The answer to a GetFolder for the inbox.
pub(crate) const INBOX: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/">
  <s:Header><h:ServerVersionInfo MajorVersion="15" MinorVersion="2" MajorBuildNumber="1544" MinorBuildNumber="4" xmlns:h="http://schemas.microsoft.com/exchange/services/2006/types"/></s:Header>
  <s:Body>
    <m:GetFolderResponse xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types">
      <m:ResponseMessages>
        <m:GetFolderResponseMessage ResponseClass="Success">
          <m:ResponseCode>NoError</m:ResponseCode>
          <m:Folders><t:Folder><t:FolderId Id="AQMkAD" ChangeKey="AQAAAB"/></t:Folder></m:Folders>
        </m:GetFolderResponseMessage>
      </m:ResponseMessages>
    </m:GetFolderResponse>
  </s:Body>
</s:Envelope>"#;

/// The MsvAvChannelBindings of a connection to this server, worked out as
/// MS-NLMP 2.2.2.1, RFC 4121 4.1.1.2 and RFC 5929 4.1 describe them: the MD5
/// of a gss_channel_bindings_struct without addresses, whose application
/// data is `tls-server-end-point:` and the SHA-256 of the certificate,
/// which is signed with SHA-256.
pub(crate) fn channel_bindings() -> [u8; 16] {
    let certificate = CertificateDer::from_pem_slice(CERT.as_bytes()).unwrap();
    let mut application_data = b"tls-server-end-point:".to_vec();
    application_data.extend_from_slice(&Sha256::digest(&certificate));
    let mut bindings = vec![0; 16];
    bindings.extend_from_slice(&(application_data.len() as u32).to_le_bytes());
    bindings.extend_from_slice(&application_data);
    Md5::digest(&bindings).into()
}

/// An answer the server gives.
#[derive(Clone, Debug)]
pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(&'static str, String)>,
    pub(crate) body: String,
    /// The parts of a body sent as they come, with chunked transfer coding,
    /// in place of `body`.
    pub(crate) chunks: Option<Chunks>,
}

/// A part of a body sent as it comes.
#[derive(Debug)]
pub(crate) enum Chunk {
    /// These bytes, as one chunk.
    Data(String),
    /// The end of the body. The connection stays open for the next request.
    End,
    /// The connection closes before the body ends.
    HangUp,
}

/// The parts of a body, as the test hands them over, which the connection
/// that sends it takes.
pub(crate) type Chunks = Arc<Mutex<Option<mpsc::UnboundedReceiver<Chunk>>>>;

impl Reply {
    pub(crate) fn new(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.to_owned(),
            chunks: None,
        }
    }

    /// A success whose body comes in the parts `chunks` hands over. The body
    /// ends once its sender is dropped.
    pub(crate) fn streamed(chunks: mpsc::UnboundedReceiver<Chunk>) -> Self {
        Self {
            chunks: Some(Arc::new(Mutex::new(Some(chunks)))),
            ..Self::new(200, "")
        }
    }

    pub(crate) fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, value.to_owned()));
        self
    }

    /// No answer at all: the server closes the connection after reading
    /// the request.
    pub(crate) fn hang_up() -> Self {
        Self::new(0, "")
    }
}

/// How the fake server behaves.
#[derive(Clone)]
pub(crate) struct Setup {
    /// The WWW-Authenticate values of a 401, each a header of its own.
    /// With none, the server answers every request without signing in.
    pub(crate) offers: Vec<&'static str>,
    /// The password it takes, for any user.
    pub(crate) password: &'static str,
    /// Whether it takes NTLM, under its own name or Negotiate's. Without
    /// it, Negotiate takes Kerberos tickets alone, as on a server whose
    /// administrator turned NTLM off.
    pub(crate) ntlm: bool,
    /// Whether NTLM signs in the connection, as IIS does by default, or
    /// only the request that carried the last message.
    pub(crate) keep_sign_in: bool,
    /// Whether it closes each connection after answering a signed-in
    /// request, saying so with `Connection: close`.
    pub(crate) close_after_answer: bool,
    /// The answer to a signed-in request, given its body.
    pub(crate) answer: Answer,
    /// The access tokens it takes as Bearer, when it offers Bearer.
    pub(crate) bearer: Option<Taken>,
    /// The KDC whose tickets it takes under Negotiate.
    pub(crate) kerberos: Option<Arc<TestKdc>>,
    /// What a success after a ticket says in `Persistent-Auth`, if
    /// anything: `true` keeps the connection signed in.
    pub(crate) persistent_auth: Option<&'static str>,
    /// Whether a success after a ticket carries the AP-REP.
    pub(crate) mutual: bool,
    /// Whether each success after a ticket carries the first AP-REP it
    /// sent, which answers none of the later tickets.
    pub(crate) replay_ap_rep: bool,
    /// How it answers Negotiate tokens in place of `kerberos`, as the
    /// tokens of a stand-in for the computer's Kerberos.
    pub(crate) negotiate: Option<Acceptor>,
}

/// How a fake server answers a Negotiate token, given its bytes.
pub(crate) type Acceptor = Arc<dyn Fn(&[u8]) -> Accepted + Send + Sync>;

/// What a fake server makes of a Negotiate token.
#[derive(Clone, Debug)]
pub(crate) enum Accepted {
    /// It wants another leg: a 401 that carries this token.
    Continue(Vec<u8>),
    /// It signs the request in. Its answer carries this last token when
    /// the setup is `mutual`.
    Done(Vec<u8>),
    /// It turns the token down, offering what it offers again.
    Refused,
}

/// Access tokens a fake server takes, which tests hand out and take back.
pub(crate) type Taken = Arc<Mutex<Vec<String>>>;

/// How the server answers a signed-in request, given its body.
pub(crate) type Answer = Arc<dyn Fn(&str) -> Reply + Send + Sync>;

impl Setup {
    /// An Exchange server that offers Negotiate and NTLM and answers a
    /// GetFolder for the inbox.
    pub(crate) fn ntlm() -> Self {
        Self {
            offers: vec!["Negotiate", "NTLM"],
            password: "s3cret",
            ntlm: true,
            keep_sign_in: true,
            close_after_answer: false,
            answer: Arc::new(|_| Reply::new(200, INBOX)),
            bearer: None,
            kerberos: None,
            persistent_auth: None,
            mutual: true,
            replay_ap_rep: false,
            negotiate: None,
        }
    }
}

/// A request as the server saw it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Seen {
    /// The connection it came on, counted from 1.
    pub(crate) connection: usize,
    /// The Authorization header's scheme, and the type of an NTLM message,
    /// as in `NTLM 1`, `Negotiate 3` or `Basic`, or `Negotiate ticket` for
    /// a Kerberos ticket. Empty without one.
    pub(crate) authorization: String,
    /// What Basic credentials said.
    pub(crate) basic: Option<String>,
    /// The Bearer token it carried.
    pub(crate) bearer: Option<String>,
    /// What an NTLM AUTHENTICATE_MESSAGE with the right password said.
    pub(super) ntlm: Option<SignedIn>,
    pub(crate) path: String,
    pub(crate) host: Option<String>,
    pub(crate) user_agent: Option<String>,
    pub(crate) content_type: Option<String>,
    pub(crate) content_length: Option<usize>,
    /// The mailbox `X-AnchorMailbox` names.
    pub(crate) anchor_mailbox: Option<String>,
    /// What `X-PreferServerAffinity` says.
    pub(crate) prefer_affinity: Option<String>,
    pub(crate) cookie: Option<String>,
    pub(crate) body: String,
}

pub(crate) struct FakeExchange {
    pub(crate) port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
    /// The protocol each connection's TLS agreed on.
    alpn: Arc<Mutex<Vec<Option<Vec<u8>>>>>,
}

impl FakeExchange {
    pub(crate) async fn start(setup: Setup) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let alpn = Arc::new(Mutex::new(Vec::new()));
        let acceptor = acceptor();
        let (kept_seen, kept_alpn) = (Arc::clone(&seen), Arc::clone(&alpn));
        let first_ap_rep: Arc<Mutex<Option<String>>> = Arc::default();
        tokio::spawn(async move {
            let mut connections = 0;
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                connections += 1;
                let (acceptor, setup) = (acceptor.clone(), setup.clone());
                let (seen, alpn) = (Arc::clone(&kept_seen), Arc::clone(&kept_alpn));
                let first_ap_rep = Arc::clone(&first_ap_rep);
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let protocol = tls.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
                    alpn.lock().unwrap().push(protocol);
                    serve(tls, connections, &setup, &seen, &first_ap_rep).await;
                });
            }
        });
        Self { port, seen, alpn }
    }

    pub(crate) fn url(&self) -> String {
        format!("https://localhost:{}/EWS/Exchange.asmx", self.port)
    }

    /// The address of its Autodiscover service.
    pub(crate) fn autodiscover_url(&self) -> String {
        format!(
            "https://localhost:{}/autodiscover/autodiscover.xml",
            self.port
        )
    }

    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    /// Each request's connection and Authorization, as in `(1, "NTLM 1")`.
    pub(crate) fn steps(&self) -> Vec<(usize, String)> {
        self.seen()
            .into_iter()
            .map(|seen| (seen.connection, seen.authorization))
            .collect()
    }

    pub(crate) fn alpn(&self) -> Vec<Option<Vec<u8>>> {
        self.alpn.lock().unwrap().clone()
    }
}

pub(crate) fn acceptor() -> tokio_rustls::TlsAcceptor {
    let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from_pem_slice(CERT.as_bytes()).unwrap()],
        PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap(),
    )
    .unwrap();
    // IIS offers HTTP/2 too. A client that offers it gets it.
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    tokio_rustls::TlsAcceptor::from(Arc::new(config))
}

/// Answer the requests of one connection.
async fn serve<S>(
    stream: S,
    connection: usize,
    setup: &Setup,
    seen: &Mutex<Vec<Seen>>,
    first_ap_rep: &Mutex<Option<String>>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut stream = BufReader::new(stream);
    let mut signed_in = false;
    // The NTLM sign-in this connection is at: the NEGOTIATE_MESSAGE that
    // began it and the CHALLENGE_MESSAGE that answered.
    let mut sign_in: Option<(Vec<u8>, Vec<u8>)> = None;
    loop {
        let Some((mut request, authorization)) = read_request(&mut stream, connection).await else {
            return;
        };
        let offered = |scheme: &str| {
            setup.offers.iter().any(|offer| {
                offer
                    .split(' ')
                    .next()
                    .unwrap()
                    .eq_ignore_ascii_case(scheme)
            })
        };
        let mut authorized = signed_in || setup.offers.is_empty();
        let mut reply = None;
        // The AP-REP that answers an accepted ticket.
        let mut ap_rep = None;
        // An empty Bearer header asks how to sign in with OAuth.
        if !authorized && authorization.as_deref() == Some("Bearer") {
            request.authorization = "Bearer".into();
        }
        if !authorized
            && let Some((scheme, token)) = authorization
                .as_deref()
                .and_then(|value| value.split_once(' '))
        {
            if scheme == "Basic" && offered("Basic") {
                request.authorization = "Basic".into();
                let decoded = String::from_utf8(BASE64.decode(token).unwrap()).unwrap();
                authorized = decoded
                    .split_once(':')
                    .is_some_and(|(_, password)| password == setup.password);
                request.basic = Some(decoded);
            } else if scheme == "Bearer" && offered("Bearer") {
                request.authorization = "Bearer".into();
                authorized = setup
                    .bearer
                    .as_ref()
                    .is_some_and(|taken| taken.lock().unwrap().iter().any(|taken| taken == token));
                request.bearer = Some(token.to_owned());
            } else if scheme == "Negotiate"
                && offered(scheme)
                && let Some(accept) = &setup.negotiate
            {
                let token = BASE64.decode(token).unwrap();
                request.authorization = format!("Negotiate {}", String::from_utf8_lossy(&token));
                match accept(&token) {
                    Accepted::Continue(next) => {
                        let offer = format!("Negotiate {}", BASE64.encode(next));
                        reply = Some(unauthorized(&[offer.as_str()]));
                    }
                    Accepted::Done(last) => {
                        authorized = true;
                        signed_in = setup.persistent_auth == Some("true");
                        ap_rep = Some(format!("Negotiate {}", BASE64.encode(last)));
                    }
                    Accepted::Refused => {}
                }
            } else if scheme == "Negotiate" && offered(scheme) && is_kerberos(token) {
                request.authorization = "Negotiate ticket".into();
                let accepted = setup
                    .kerberos
                    .as_ref()
                    .and_then(|kdc| kdc.accept(&format!("Negotiate {token}")));
                if let Some(answer) = accepted {
                    authorized = true;
                    signed_in = setup.persistent_auth == Some("true");
                    let first = first_ap_rep
                        .lock()
                        .unwrap()
                        .get_or_insert_with(|| answer.clone())
                        .clone();
                    ap_rep = Some(if setup.replay_ap_rep { first } else { answer });
                }
            } else if (scheme == "NTLM" || scheme == "Negotiate") && offered(scheme) && setup.ntlm {
                let message = BASE64.decode(token).unwrap();
                let kind = message_type(&message).unwrap();
                request.authorization = format!("{scheme} {kind}");
                match (kind, sign_in.take()) {
                    (1, _) => {
                        let filetime = 0x01db_4c2a_0000_0000;
                        let challenge = challenge_message(
                            WINDOWS_FLAGS,
                            rand::random(),
                            &windows_target_info(filetime),
                        );
                        let offer = format!("{scheme} {}", BASE64.encode(&challenge));
                        reply = Some(unauthorized(&[offer.as_str()]));
                        sign_in = Some((message, challenge));
                    }
                    (3, Some((negotiate, challenge))) => {
                        let accepted = verify(&negotiate, &challenge, &message, setup.password);
                        // Extended Protection as Exchange's back end sets
                        // it: the sign-in has to be bound to this
                        // connection.
                        if accepted.as_ref().is_some_and(|accepted| {
                            accepted.channel_bindings == Some(channel_bindings())
                        }) {
                            authorized = true;
                            signed_in = setup.keep_sign_in;
                        }
                        request.ntlm = accepted;
                    }
                    _ => {}
                }
            }
        }
        let body = request.body.clone();
        seen.lock().unwrap().push(request);
        let mut reply = match reply {
            Some(reply) => reply,
            None if authorized => (setup.answer)(&body),
            None => unauthorized(&setup.offers),
        };
        if let Some(ap_rep) = ap_rep {
            if setup.mutual {
                reply = reply.header("WWW-Authenticate", &ap_rep);
            }
            if let Some(persistent) = setup.persistent_auth {
                reply = reply.header("Persistent-Auth", persistent);
            }
        }
        if reply.status == 0 {
            return;
        }
        let close = authorized && setup.close_after_answer;
        let mut head = format!("HTTP/1.1 {} {}\r\n", reply.status, reason(reply.status));
        for (name, value) in &reply.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        if close {
            head.push_str("Connection: close\r\n");
        }
        let chunks = reply
            .chunks
            .as_ref()
            .and_then(|chunks| chunks.lock().unwrap().take());
        if let Some(chunks) = chunks {
            head.push_str(
                "Content-Type: text/xml; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\r\n",
            );
            match send_chunks(stream, &head, chunks).await {
                Some(kept) => {
                    stream = kept;
                    continue;
                }
                None => return,
            }
        }
        head.push_str(&format!(
            "Content-Type: text/xml; charset=utf-8\r\nContent-Length: {}\r\n\r\n",
            reply.body.len()
        ));
        let stream = stream.get_mut();
        if stream.write_all(head.as_bytes()).await.is_err()
            || stream.write_all(reply.body.as_bytes()).await.is_err()
            || stream.flush().await.is_err()
        {
            return;
        }
        if close {
            let _ = stream.shutdown().await;
            return;
        }
    }
}

/// Send the head of an answer, then its body in the parts `chunks` hands
/// over (RFC 9112 7.1), until the client closes the connection. The
/// connection back once the body ended, or `None` when it's done with.
async fn send_chunks<S>(
    stream: BufReader<S>,
    head: &str,
    mut chunks: mpsc::UnboundedReceiver<Chunk>,
) -> Option<BufReader<S>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let ended = async {
        if writer.write_all(head.as_bytes()).await.is_err() || writer.flush().await.is_err() {
            return false;
        }
        let mut byte = [0; 1];
        loop {
            // The client sends nothing while the body comes, so anything
            // read is the connection's end.
            let chunk = tokio::select! {
                chunk = chunks.recv() => chunk,
                _ = reader.read(&mut byte) => return false,
            };
            let bytes = match chunk {
                Some(Chunk::Data(data)) if data.is_empty() => continue,
                Some(Chunk::Data(data)) => format!("{:x}\r\n{data}\r\n", data.len()),
                Some(Chunk::End) | None => "0\r\n\r\n".to_owned(),
                Some(Chunk::HangUp) => return false,
            };
            if writer.write_all(bytes.as_bytes()).await.is_err() || writer.flush().await.is_err() {
                return false;
            }
            if bytes.starts_with("0\r\n") {
                return true;
            }
        }
    }
    .await;
    ended.then(|| reader.unsplit(writer))
}

/// Whether a Negotiate token is a GSS-API initial token (RFC 2743 3.1), as a
/// Kerberos ticket goes, rather than an NTLM message.
fn is_kerberos(token: &str) -> bool {
    BASE64
        .decode(token)
        .is_ok_and(|token| token.first() == Some(&0x60))
}

/// A 401 with these WWW-Authenticate values and a page, as IIS sends.
fn unauthorized(offers: &[&str]) -> Reply {
    let mut reply = Reply::new(401, "<html><body>401 - Unauthorized</body></html>");
    for offer in offers {
        reply = reply.header("WWW-Authenticate", offer);
    }
    reply
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        302 => "Found",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Other",
    }
}

/// The next request of a connection, and its Authorization header.
async fn read_request<S>(
    stream: &mut BufReader<S>,
    connection: usize,
) -> Option<(Seen, Option<String>)>
where
    S: tokio::io::AsyncRead + Unpin,
{
    let mut line = String::new();
    if stream.read_line(&mut line).await.ok()? == 0 {
        return None;
    }
    let path = line
        .strip_prefix("POST ")
        .and_then(|rest| rest.strip_suffix(" HTTP/1.1\r\n"))
        .unwrap_or_else(|| panic!("{line}"));
    let mut request = Seen {
        connection,
        path: path.to_owned(),
        ..Seen::default()
    };
    let mut authorization = None;
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).await.ok()?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        let value = value.trim().to_owned();
        match name.to_ascii_lowercase().as_str() {
            "authorization" => authorization = Some(value),
            "host" => request.host = Some(value),
            "user-agent" => request.user_agent = Some(value),
            "content-type" => request.content_type = Some(value),
            "content-length" => request.content_length = value.parse().ok(),
            "x-anchormailbox" => request.anchor_mailbox = Some(value),
            "x-preferserveraffinity" => request.prefer_affinity = Some(value),
            "cookie" => request.cookie = Some(value),
            _ => {}
        }
    }
    let mut body = vec![0; request.content_length.unwrap_or(0)];
    stream.read_exact(&mut body).await.ok()?;
    request.body = String::from_utf8(body).unwrap();
    Some((request, authorization))
}
