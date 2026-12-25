//! Redirecting a message: it goes on as it arrived, with its own sender,
//! text, files and signatures, and Resent fields say who passed it on
//! (RFC 5322, section 3.6.6).

use crate::Core;
use crate::db::repo;
use crate::error::{CoreError, Result};
use crate::mime::{self, check_addresses, new_message_id};
use crate::models::{AccountConfig, Address, MailProtocol};
use crate::smtp;

/// The mail servers of Google and Microsoft put the account's own address in
/// place of a sender they don't know, or refuse the message.
const REPLACE_THE_SENDER: [&str; 5] = [
    "gmail.com",
    "googlemail.com",
    "office365.com",
    "outlook.com",
    "hotmail.com",
];

impl AccountConfig {
    /// Whether the account can send a message that somebody else has written.
    pub fn redirects_mail(&self) -> bool {
        let host = self.smtp_host.to_ascii_lowercase();
        let replaces = REPLACE_THE_SENDER.iter().any(|domain| {
            host.strip_suffix(*domain)
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        });
        matches!(self.mail_protocol, MailProtocol::Imap | MailProtocol::Pop3)
            && self.sends_mail()
            && !replaces
    }
}

/// `original` with who passes it on to whom above it, and without the people
/// it was blind copied to.
fn redirected(original: &[u8], from: &str, to: &[Address], date: &str) -> Result<Vec<u8>> {
    check_addresses(to)?;
    let to: Vec<&str> = to.iter().map(|to| to.email.as_str()).collect();
    let domain = from
        .rsplit_once('@')
        .map_or("localhost", |(_, domain)| domain);
    let mut message = format!(
        "Resent-Date: {date}\r\nResent-From: {from}\r\nResent-To: {}\r\nResent-Message-ID: {}\r\n",
        to.join(",\r\n "),
        new_message_id(domain),
    )
    .into_bytes();
    message.extend(mime::without_bcc(original));
    Ok(message)
}

impl Core {
    /// Sends a message on to `to` at once, from the address of its account.
    pub async fn redirect_message(&self, message_id: i64, to: &[Address]) -> Result<()> {
        if to.is_empty() {
            return Err(CoreError::Other("the message has no new recipient".into()));
        }
        let account = self
            .db
            .read(move |conn| {
                let account_id: i64 = conn.query_row(
                    "SELECT account_id FROM messages WHERE id = ?1 AND is_draft = 0",
                    [message_id],
                    |row| row.get(0),
                )?;
                repo::accounts::get_config(conn, account_id)
            })
            .await?
            .ok_or_else(|| CoreError::NotFound("account".into()))?;
        if !account.redirects_mail() {
            return Err(CoreError::Other(format!(
                "{} can't send a message in the name of its sender",
                account.email
            )));
        }
        let original = self.message_original(message_id).await?;
        let date = chrono::Local::now().to_rfc2822();
        let message = redirected(&original, &account.email, to, &date)?;
        let recipients: Vec<String> = to.iter().map(|to| to.email.clone()).collect();
        let auth = smtp::account_auth(&self.sync_ctx(), &account).await?;
        smtp::send_raw(&account, &auth, &account.email, &recipients, &message).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Paths;
    use crate::db::testutil;
    use crate::models::{ConnectionSecurity, LoginMethod};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    const DATE: &str = "Tue, 22 Dec 2026 16:00:00 +0100";

    fn address(email: &str) -> Address {
        Address {
            name: None,
            email: email.into(),
        }
    }

    #[test]
    fn the_original_sender_stays() {
        let original = b"DKIM-Signature: v=1\r\nFrom: Ana <ana@client.example>\r\n\
            To: me@company.example\r\nMessage-ID: <1@client.example>\r\n\r\nContract\r\n";
        let to = [
            address("books@office.example"),
            address("sam@office.example"),
        ];
        let message = redirected(original, "me@company.example", &to, DATE).unwrap();

        assert!(message.ends_with(original));
        let added = String::from_utf8(message[..message.len() - original.len()].into()).unwrap();
        assert!(
            added.starts_with(&format!(
                "Resent-Date: {DATE}\r\nResent-From: me@company.example\r\n\
                 Resent-To: books@office.example,\r\n sam@office.example\r\nResent-Message-ID: <"
            )),
            "{added}"
        );
        assert!(added.ends_with("@company.example>\r\n"), "{added}");
    }

    #[test]
    fn bcc_never_goes_along() {
        let original = b"From: me@company.example\r\nBcc: boss@company.example,\r\n \
            partner@home.example\r\nSubject: Offer\r\n\r\nBcc: the text stays\r\n";
        let to = [address("a@b.example")];
        let message = redirected(original, "me@company.example", &to, DATE).unwrap();
        let message = String::from_utf8(message).unwrap();
        assert!(!message.contains("boss@") && !message.contains("partner@"));
        let rest = "From: me@company.example\r\nSubject: Offer\r\n\r\nBcc: the text stays\r\n";
        assert!(message.ends_with(rest), "{message}");
    }

    #[test]
    fn an_address_cannot_add_a_header() {
        let to = [address("a@b.example\r\nBcc: c@d.example")];
        let original = b"From: x@y.example\r\n\r\n";
        assert!(redirected(original, "me@company.example", &to, DATE).is_err());
    }

    #[test]
    fn a_server_that_replaces_the_sender_gets_nothing() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::migrations::run(&mut conn).unwrap();
        testutil::seed_account(&conn);
        let mut account = repo::accounts::get_config(&conn, 1).unwrap().unwrap();
        let mut redirects = |protocol, host: &str| {
            account.mail_protocol = protocol;
            account.smtp_host = host.into();
            account.redirects_mail()
        };
        assert!(redirects(MailProtocol::Imap, "mail.notgmail.com"));
        assert!(redirects(MailProtocol::Pop3, "smtp.company.example"));
        assert!(!redirects(MailProtocol::Imap, "smtp.Gmail.com"));
        assert!(!redirects(MailProtocol::Imap, "smtp-relay.gmail.com"));
        assert!(!redirects(MailProtocol::Imap, "smtp.office365.com"));
        assert!(!redirects(MailProtocol::Imap, ""));
        assert!(!redirects(MailProtocol::Gmail, "smtp.company.example"));
    }

    /// An SMTP server that takes one message, and gives its envelope and the
    /// message as they came.
    async fn smtp_server() -> (u16, tokio::task::JoinHandle<(Vec<String>, String)>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(tcp);
            stream.write_all(b"220 localhost ESMTP\r\n").await.unwrap();
            let (mut envelope, mut message, mut in_data) = (Vec::new(), String::new(), false);
            let mut line = String::new();
            while stream.read_line(&mut line).await.unwrap_or(0) != 0 {
                let answer = match line.trim_end() {
                    "." if in_data => {
                        in_data = false;
                        "250 Queued\r\n"
                    }
                    _ if in_data => {
                        message.push_str(&line);
                        ""
                    }
                    "DATA" => {
                        in_data = true;
                        "354 Continue\r\n"
                    }
                    "QUIT" => break,
                    command => {
                        if command.starts_with("MAIL FROM:") || command.starts_with("RCPT TO:") {
                            envelope.push(command.to_owned());
                        }
                        "250 OK\r\n"
                    }
                };
                if stream.write_all(answer.as_bytes()).await.is_err() {
                    break;
                }
                line.clear();
            }
            (envelope, message)
        });
        (port, served)
    }

    #[tokio::test]
    async fn a_redirected_message_goes_out_as_it_arrived() {
        const ORIGINAL: &str = "From: Ana <ana@client.example>\r\nTo: me@test.dev\r\n\
            Subject: Contract\r\nMessage-ID: <1@client.example>\r\n\r\nSigned.\r\n";
        let folder = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(folder.path()))
            .await
            .unwrap();
        let file = folder.path().join("original.eml");
        std::fs::write(&file, ORIGINAL).unwrap();
        let (port, server) = smtp_server().await;
        let message_id = core
            .db
            .write(move |conn| {
                testutil::seed_account(conn);
                conn.execute(
                    "UPDATE accounts SET smtp_host = '127.0.0.1', smtp_port = ?1",
                    [port],
                )?;
                let mut settings = repo::accounts::get_config(conn, 1)?.unwrap().settings;
                settings.connection.smtp_security = ConnectionSecurity::None;
                settings.connection.smtp_login = LoginMethod::None;
                repo::accounts::set_settings(conn, 1, &settings)?;
                let (_, id) = testutil::seed_message(conn, "ana@client.example", "Contract", false);
                conn.execute(
                    "UPDATE messages SET raw_path = ?1 WHERE id = ?2",
                    rusqlite::params![file.to_string_lossy(), id],
                )?;
                Ok(id)
            })
            .await
            .unwrap();

        assert!(core.redirect_message(message_id, &[]).await.is_err());
        core.redirect_message(message_id, &[address("books@office.example")])
            .await
            .unwrap();

        let (envelope, sent) = server.await.unwrap();
        assert!(envelope[0].starts_with("MAIL FROM:<me@test.dev>"));
        assert!(envelope[1].starts_with("RCPT TO:<books@office.example>"));
        assert_eq!(envelope.len(), 2);
        assert!(sent.contains("Resent-From: me@test.dev\r\nResent-To: books@office.example\r\n"));
        assert!(sent.ends_with(ORIGINAL), "{sent}");
    }
}
