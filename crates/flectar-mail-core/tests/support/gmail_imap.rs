//! Gmail's IMAP server for the IMAP IDLE tests of a Gmail account (#677): a
//! local IMAP server, and a proxy of the account that sends its tunnel to
//! Gmail's IMAP server to the local one. The account connects only to Gmail's
//! own IMAP server, thus it reaches the local one through its proxy.
//! A file that uses this module also uses `support/gmail.rs`, thus it keeps
//! to one test.

use flectar_mail_core::Core;
use flectar_mail_core::accounts::credentials::{
    CredentialStore, DevelopmentFileCredentialStore, Slot,
};
use flectar_mail_core::config::Paths;
use flectar_mail_core::net::proxy;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

/// Names Gmail's IMAP server, which the test process trusts.
const CERT: &str = include_str!("../fixtures/tls/gmail.pem");
const KEY: &str = include_str!("../fixtures/tls/server-key.pem");

/// The local IMAP server with Gmail's Inbox.
pub struct Imap {
    pub port: u16,
    /// Every command of every client, in order.
    pub commands: Arc<Mutex<Vec<String>>>,
    /// Receives one message each time a client starts to wait in IDLE.
    pub idles: mpsc::UnboundedReceiver<()>,
    /// Lines to send to the client that waits in IDLE.
    pub push: mpsc::UnboundedSender<String>,
    /// When true, the server refuses each sign-in, as Gmail does when IMAP
    /// is off for the account.
    pub refuse: Arc<AtomicBool>,
}

impl Imap {
    pub fn commands(&self) -> Vec<String> {
        self.commands.lock().unwrap().clone()
    }

    /// How many times a client sent a command that starts with `verb`.
    pub fn count(&self, verb: &str) -> usize {
        let commands = self.commands();
        commands
            .iter()
            .filter(|command| command.split(' ').next() == Some(verb))
            .count()
    }
}

/// Start the local IMAP server. It accepts any number of clients, one after
/// the other.
pub async fn start_imap() -> Imap {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let (idling, idles) = mpsc::unbounded_channel();
    let (push, pushes) = mpsc::unbounded_channel::<String>();
    let pushes = Arc::new(tokio::sync::Mutex::new(pushes));
    let refuse = Arc::new(AtomicBool::new(false));
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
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
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let server = (commands.clone(), idling, pushes, refuse.clone());
    tokio::spawn(async move {
        let (commands, idling, pushes, refuse) = server;
        while let Ok((tcp, _)) = listener.accept().await {
            let Ok(stream) = acceptor.accept(tcp).await else {
                continue;
            };
            let client = (commands.clone(), idling.clone(), pushes.clone());
            let refuse = refuse.load(Ordering::SeqCst);
            tokio::spawn(async move {
                let (commands, idling, pushes) = client;
                let stream = BufReader::new(stream);
                let _ = serve(stream, refuse, commands, idling, pushes).await;
            });
        }
    });
    Imap {
        port,
        commands,
        idles,
        push,
        refuse,
    }
}

async fn serve(
    mut stream: BufReader<tokio_rustls::server::TlsStream<TcpStream>>,
    refuse: bool,
    commands: Arc<Mutex<Vec<String>>>,
    idling: mpsc::UnboundedSender<()>,
    pushes: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<String>>>,
) -> std::io::Result<()> {
    stream
        .write_all(b"* OK [CAPABILITY IMAP4rev1 IDLE AUTH=XOAUTH2] Gimap ready\r\n")
        .await?;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let (tag, command) = line.trim_end().split_once(' ').unwrap_or(("", ""));
        let tag = tag.to_owned();
        commands.lock().unwrap().push(command.to_owned());
        let answer = match command.split(' ').next().unwrap_or_default() {
            "AUTHENTICATE" => {
                stream.write_all(b"+ \r\n").await?;
                let mut response = String::new();
                stream.read_line(&mut response).await?;
                if refuse {
                    format!("{tag} NO [AUTHENTICATIONFAILED] Invalid credentials (Failure)\r\n")
                } else {
                    format!("{tag} OK me@gmail.example authenticated (Success)\r\n")
                }
            }
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK Success\r\n"),
            "EXAMINE" => format!(
                "* FLAGS (\\Seen)\r\n* OK [UIDVALIDITY 3] UIDs valid.\r\n* 0 EXISTS\r\n\
                 {tag} OK [READ-ONLY] INBOX selected. (Success)\r\n"
            ),
            "IDLE" => {
                stream.write_all(b"+ idling\r\n").await?;
                let _ = idling.send(());
                let mut pushes = pushes.lock().await;
                let mut done = String::new();
                loop {
                    tokio::select! {
                        read = stream.read_line(&mut done) => {
                            if read? == 0 {
                                return Ok(());
                            }
                            break;
                        }
                        Some(push) = pushes.recv() => {
                            stream.write_all(format!("{push}\r\n").as_bytes()).await?;
                        }
                    }
                }
                commands.lock().unwrap().push(done.trim_end().to_owned());
                format!("{tag} OK IDLE terminated (Success)\r\n")
            }
            "LOGOUT" => format!("* BYE LOGOUT Requested\r\n{tag} OK 73 good day (Success)\r\n"),
            _ => format!("{tag} BAD Unknown command\r\n"),
        };
        stream.write_all(answer.as_bytes()).await?;
    }
}

/// The account's proxy. It sends the tunnel to Gmail's IMAP server to the
/// local IMAP server on `imap`, and counts it in `imap_tunnels`. It sends
/// every other tunnel to the local Gmail server on `gmail`.
pub async fn start_proxy(gmail: u16, imap: u16, imap_tunnels: Arc<AtomicUsize>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let imap_tunnels = imap_tunnels.clone();
            tokio::spawn(async move {
                let _ = tunnel(tcp, gmail, imap, &imap_tunnels).await;
            });
        }
    });
    port
}

async fn tunnel(
    tcp: TcpStream,
    gmail: u16,
    imap: u16,
    imap_tunnels: &AtomicUsize,
) -> std::io::Result<()> {
    let mut client = BufReader::new(tcp);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if client.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        head += &line;
        if line == "\r\n" {
            break;
        }
    }
    let mut server = if head.starts_with("CONNECT imap.gmail.com:993 ") {
        imap_tunnels.fetch_add(1, Ordering::SeqCst);
        client
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .await?;
        TcpStream::connect(("127.0.0.1", imap)).await?
    } else {
        // The local Gmail server answers the request itself.
        let mut server = TcpStream::connect(("127.0.0.1", gmail)).await?;
        server.write_all(head.as_bytes()).await?;
        server
    };
    tokio::io::copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}

/// A Gmail account (1) with `settings` that reaches its servers through the
/// proxy on `proxy`.
pub async fn start_core(dir: &std::path::Path, proxy: u16, settings: Value) -> Core {
    let credentials = DevelopmentFileCredentialStore::new(dir.join("credentials.json"));
    let sign_in = json!({"version": 1, "refresh_token": "refresh", "client_id": "client"});
    credentials
        .store(1, Slot::OAuthBundle, &sign_in.to_string())
        .unwrap();
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(dir), Arc::new(credentials))
        .await
        .unwrap();
    let settings = settings.to_string();
    // The account never connects to the IMAP server that it stores.
    core.db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO accounts
                   (id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json)
                 VALUES
                   (1,'me@gmail.example','gmail','oauth2','me@gmail.example','127.0.0.1',1,'127.0.0.1',1,0,'gmail',?1)",
                rusqlite::params![settings],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let server = proxy::ManualProxy {
        kind: proxy::ProxyKind::Http,
        host: "127.0.0.1".into(),
        port: proxy,
        user: String::new(),
        bypass: String::new(),
    };
    let own = proxy::AccountOverride::Own(proxy::Manual::new(&server, None));
    proxy::set_account(1, Some(own));
    core.start_accounts_now().await;
    core
}
