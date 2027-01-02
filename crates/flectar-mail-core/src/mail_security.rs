//! OpenPGP/MIME via the installed GnuPG 2.x engine. Private keys and passphrases
//! stay with gpg-agent; account settings contain only public fingerprints.
use crate::{
    Core,
    db::{Db, repo},
    error::{CoreError, Result},
    models::Address,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_CRYPTO_BYTES: usize = 100 * 1024 * 1024;
const MAX_STATUS_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MailSecurity {
    pub signing_fingerprint: String,
    pub sign_by_default: bool,
    pub require_encryption: bool,
    /// Explicitly verified email -> full primary fingerprint bindings.
    pub recipient_keys: BTreeMap<String, String>,
}
impl MailSecurity {
    pub fn enabled(&self) -> bool {
        self.sign_by_default || self.require_encryption
    }
    pub fn validate(&mut self) -> Result<()> {
        self.signing_fingerprint = fingerprint(&self.signing_fingerprint, !self.enabled())?;
        if self.recipient_keys.len() > 500 {
            return Err(error("Too many recipient keys"));
        }
        let mut keys = BTreeMap::new();
        for (email, key) in &self.recipient_keys {
            let email = email.trim().to_lowercase();
            if email.parse::<lettre::Address>().is_err() {
                return Err(error("Invalid recipient email address"));
            }
            if keys.insert(email, fingerprint(key, false)?).is_some() {
                return Err(error("Duplicate recipient address"));
            }
        }
        self.recipient_keys = keys;
        Ok(())
    }
}
fn error(message: &str) -> CoreError {
    CoreError::Other(format!("OpenPGP: {message}"))
}
fn fingerprint(value: &str, allow_empty: bool) -> Result<String> {
    let value: String = value.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if (allow_empty && value.is_empty())
        || (matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        Ok(value.to_ascii_uppercase())
    } else {
        Err(error("Use the full 40- or 64-digit key fingerprint"))
    }
}

/// How a call of GnuPG ended: with its output and status lines, or only the
/// latter.
enum Call {
    Done(Vec<u8>, String),
    Failed(String),
}

#[derive(Clone, Default)]
pub struct Gpg {
    // Test engines use isolated keyrings. Production uses the user's GnuPG home.
    home: Option<PathBuf>,
}
impl Gpg {
    async fn run(&self, args: &[String], input: Option<&[u8]>) -> Result<(Vec<u8>, String)> {
        let flatpak = cfg!(target_os = "linux") && Path::new("/.flatpak-info").exists();
        self.run_where(flatpak, args, input).await
    }

    async fn run_where(
        &self,
        flatpak: bool,
        args: &[String],
        input: Option<&[u8]>,
    ) -> Result<(Vec<u8>, String)> {
        if cfg!(mobile) {
            return Err(error("OpenPGP requires desktop GnuPG"));
        }
        if input.is_some_and(|data| data.len() > MAX_CRYPTO_BYTES) {
            return Err(error("Message exceeds the 100 MiB OpenPGP limit"));
        }
        let mut call = self.call(true, args, input).await?;
        if matches!(&call, Call::Failed(status) if no_home(status)) {
            // A folder made in the Flatpak's sandbox goes when the app closes,
            // with the keys in it.
            if flatpak {
                return Err(error(
                    "The Flatpak can't reach your GnuPG keys. Use another package of the app for OpenPGP",
                ));
            }
            // GnuPG makes its folder the first time it runs, but never with
            // --no-options. Without the folder there are no options yet.
            self.call(false, &["--list-keys".into()], None).await?;
            call = self.call(true, args, input).await?;
        }
        match call {
            Call::Done(data, status) => Ok((data, status)),
            Call::Failed(status) => Err(error(failure(&status))),
        }
    }

    async fn call(&self, no_options: bool, args: &[String], input: Option<&[u8]>) -> Result<Call> {
        let status_file = tempfile::NamedTempFile::new()?;
        let mut cmd = tokio::process::Command::new("gpg");
        if no_options {
            cmd.arg("--no-options");
        }
        cmd.args([
            "--batch",
            "--yes",
            "--no-auto-key-retrieve",
            "--auto-key-locate",
            "clear",
            "--status-file",
        ]);
        cmd.arg(status_file.path());
        if let Some(home) = &self.home {
            cmd.arg("--homedir").arg(home);
        }
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|_| error("Install GnuPG 2.x and make gpg available on PATH"))?;
        let mut stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let task = async {
            let write = async {
                if let Some(input) = input {
                    stdin.write_all(input).await?;
                }
                drop(stdin);
                Ok::<_, std::io::Error>(())
            };
            let read = async {
                let mut data = Vec::new();
                stdout
                    .take((MAX_CRYPTO_BYTES + 1) as u64)
                    .read_to_end(&mut data)
                    .await?;
                Ok::<_, std::io::Error>(data)
            };
            let status = async {
                let mut data = Vec::new();
                stderr.take(1024 * 1024).read_to_end(&mut data).await?;
                Ok::<_, std::io::Error>(data)
            };
            let (_, data, _diagnostics) = tokio::try_join!(write, read, status)?;
            if data.len() > MAX_CRYPTO_BYTES {
                return Err(error("OpenPGP output exceeds the size limit"));
            }
            let exit = child.wait().await?;
            let mut status_bytes = Vec::new();
            tokio::fs::File::open(status_file.path())
                .await?
                .take((MAX_STATUS_BYTES + 1) as u64)
                .read_to_end(&mut status_bytes)
                .await?;
            if status_bytes.len() > MAX_STATUS_BYTES {
                return Err(error("GnuPG status exceeds the size limit"));
            }
            let status = String::from_utf8_lossy(&status_bytes).into_owned();
            // Expired/revoked signatures can accompany a successful GnuPG
            // exit. Never downgrade a failed signature to unsigned plaintext.
            if invalid_signature(&status) {
                return Err(error(
                    "The digital signature is invalid, expired, or revoked",
                ));
            }
            let partial_success = exit.code() == Some(2)
                && if args == ["--decrypt"] {
                    decrypted_despite_exit_status(&status)
                } else {
                    args.first().is_some_and(|arg| arg == "--verify")
                        && unchecked_signature_only(&status)
                };
            if !exit.success() && !partial_success {
                return Ok(Call::Failed(status));
            }
            Ok(Call::Done(data, status))
        };
        tokio::time::timeout(Duration::from_secs(120), task)
            .await
            .map_err(|_| error("GnuPG timed out"))?
    }

    /// GnuPG chooses its supported default key algorithms. Its pinentry asks
    /// for the new passphrase; no secret enters our process or settings.
    pub async fn generate_key(&self, email: &str) -> Result<String> {
        if email.parse::<lettre::Address>().is_err() || email.starts_with('-') {
            return Err(error("Choose a valid account email address"));
        }
        // Without its folder GnuPG can ask for the passphrase and keep the
        // private key before it fails, so the folder has to be there first.
        self.list_keys(false).await?;
        let (_, status) = self
            .run(
                &[
                    "--pinentry-mode".into(),
                    "ask".into(),
                    "--quick-generate-key".into(),
                    email.to_owned(),
                    "default".into(),
                    "default".into(),
                    "2y".into(),
                ],
                None,
            )
            .await?;
        let key = status
            .lines()
            .find_map(|s| s.strip_prefix("[GNUPG:] KEY_CREATED "))
            .and_then(|s| s.split_whitespace().nth(1))
            .ok_or_else(|| error("GnuPG did not confirm key creation"))?;
        fingerprint(key, false)
    }

    pub async fn list_keys(&self, secret: bool) -> Result<String> {
        let (data, _) = self
            .run(
                &[
                    "--with-colons".into(),
                    "--fixed-list-mode".into(),
                    if secret {
                        "--list-secret-keys"
                    } else {
                        "--list-keys"
                    }
                    .into(),
                ],
                None,
            )
            .await?;
        Ok(String::from_utf8_lossy(&data).into_owned())
    }

    pub async fn import_key(&self, data: &[u8]) -> Result<()> {
        if data.len() > 1024 * 1024 {
            return Err(error("Key files must be smaller than 1 MiB"));
        }
        self.run(&["--import".into()], Some(data)).await?;
        Ok(())
    }

    pub async fn export_public_key(&self, key: &str) -> Result<Vec<u8>> {
        let key = fingerprint(key, false)?;
        let (data, _) = self
            .run(&["--armor".into(), "--export".into(), key], None)
            .await?;
        if data.is_empty() {
            return Err(error("Public key not found"));
        }
        Ok(data)
    }

    /// Validate exact primary fingerprints, non-expired/revoked keys, UID email
    /// binding, and usable signing/encryption capability. GPG chooses subkeys.
    async fn check_key(
        &self,
        key: &str,
        email: &str,
        secret: bool,
        capability: char,
    ) -> Result<()> {
        let key = fingerprint(key, false)?;
        let listing = self.listing(&key, secret).await?;
        validate_listing(&listing, &key, email, capability)
    }

    /// GnuPG's `--with-colons` listing of `key`, a full primary fingerprint.
    async fn listing(&self, key: &str, secret: bool) -> Result<String> {
        let (data, _) = self
            .run(
                &[
                    "--with-colons".into(),
                    "--fixed-list-mode".into(),
                    if secret {
                        "--list-secret-keys"
                    } else {
                        "--list-keys"
                    }
                    .into(),
                    key.to_owned(),
                ],
                None,
            )
            .await?;
        Ok(String::from_utf8_lossy(&data).into_owned())
    }

    /// Whether the keyring has `key`, a full primary fingerprint, with a
    /// user ID for `email`. Whether the key could still sign is GnuPG's to
    /// say when it checks the signature.
    async fn claims(&self, key: &str, email: &str) -> bool {
        self.listing(key, false).await.is_ok_and(|listing| {
            let listed = read_listing(&listing, key, email, 'S');
            listed.exact && listed.claims
        })
    }

    pub async fn preflight(
        &self,
        policy: &MailSecurity,
        sender: &str,
        recipients: &[Address],
    ) -> Result<()> {
        let mut checked = policy.clone();
        checked.validate()?;
        if !checked.enabled() {
            return Ok(());
        }
        if checked.sign_by_default {
            self.check_key(&checked.signing_fingerprint, sender, true, 'S')
                .await?;
        }
        if checked.require_encryption {
            self.check_key(&checked.signing_fingerprint, sender, true, 'E')
                .await?;
            for recipient in recipients {
                if recipient.email.eq_ignore_ascii_case(sender) {
                    continue;
                }
                let key = checked
                    .recipient_keys
                    .get(&recipient.email.to_lowercase())
                    .ok_or_else(|| {
                        error(&format!(
                            "Verify a public key for {} before sending. Encryption is required",
                            recipient.email
                        ))
                    })?;
                self.check_key(key, &recipient.email, false, 'E').await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn protect(
        &self,
        raw: &[u8],
        policy: &MailSecurity,
        sender: &str,
        recipients: &[Address],
    ) -> Result<Vec<u8>> {
        if !policy.enabled() {
            return Ok(raw.to_vec());
        }
        let mut normalized = policy.clone();
        normalized.validate()?;
        let policy = &normalized;
        self.preflight(policy, sender, recipients).await?;
        let (headers, mut entity) = split_entity(raw)?;
        if policy.sign_by_default {
            entity = crate::mime::seven_bit_for_signing(&entity)
                .ok_or_else(|| error("Malformed MIME message"))?;
            let (signature, status) = self
                .run(
                    &[
                        "--armor".into(),
                        "--digest-algo".into(),
                        "SHA256".into(),
                        "--local-user".into(),
                        policy.signing_fingerprint.clone(),
                        "--detach-sign".into(),
                    ],
                    Some(&entity),
                )
                .await?;
            if !status.contains("[GNUPG:] SIG_CREATED ") {
                return Err(error("GnuPG did not confirm the signature"));
            }
            entity = multipart("signed", "application/pgp-signature", Some("pgp-sha256"), &entity,
                &format!("Content-Type: application/pgp-signature; name=\"signature.asc\"\r\nContent-Disposition: attachment; filename=\"signature.asc\"\r\n\r\n{}", String::from_utf8_lossy(&signature)).into_bytes());
        }
        if policy.require_encryption {
            // Trust is explicit in our email/fingerprint bindings, never inferred
            // from a matching UID. Hidden recipients prevent Bcc key-id leaks.
            let mut args = vec![
                "--armor".into(),
                "--trust-model".into(),
                "always".into(),
                "--throw-keyids".into(),
                "--recipient".into(),
                policy.signing_fingerprint.clone(),
            ];
            for recipient in recipients {
                if let Some(key) = policy.recipient_keys.get(&recipient.email.to_lowercase()) {
                    args.extend(["--recipient".into(), key.clone()]);
                }
            }
            args.push("--encrypt".into());
            let (ciphertext, status) = self.run(&args, Some(&entity)).await?;
            if !status.contains("[GNUPG:] END_ENCRYPTION") {
                return Err(error("GnuPG did not confirm encryption"));
            }
            entity = multipart("encrypted", "application/pgp-encrypted", None,
                b"Content-Type: application/pgp-encrypted\r\n\r\nVersion: 1\r\n",
                &format!("Content-Type: application/octet-stream; name=\"encrypted.asc\"\r\nContent-Disposition: inline; filename=\"encrypted.asc\"\r\n\r\n{}", String::from_utf8_lossy(&ciphertext)).into_bytes());
        }
        Ok([headers, entity].concat())
    }
}

fn validate_listing(listing: &str, key: &str, email: &str, capability: char) -> Result<()> {
    let listed = read_listing(listing, key, email, capability);
    if listed.exact && listed.valid && listed.claims {
        Ok(())
    } else {
        Err(error(
            "Key must be valid, match the email address, and support the requested operation",
        ))
    }
}

/// What a `--with-colons` listing says about `key`.
struct Listed {
    /// Its primary key has exactly that fingerprint.
    exact: bool,
    /// It is neither revoked, expired nor disabled, and can do `capability`.
    valid: bool,
    /// A user ID still in force names the address.
    claims: bool,
}

fn read_listing(listing: &str, key: &str, email: &str, capability: char) -> Listed {
    let mut primary = false;
    let mut exact = false;
    let mut valid = false;
    let mut uid = false;
    for line in listing.lines() {
        let fields: Vec<_> = line.split(':').collect();
        if fields.len() < 10 {
            continue;
        }
        match fields[0] {
            "pub" | "sec" => {
                primary = true;
                valid = !matches!(fields[1], "r" | "e" | "d" | "i")
                    && fields
                        .get(11)
                        .is_some_and(|value| value.contains(capability) && !value.contains('D'))
                    && fields[6].parse::<i64>().map_or(true, |expiry| {
                        expiry == 0 || expiry > chrono::Utc::now().timestamp()
                    });
            }
            "sub" | "ssb" => primary = false,
            "fpr" if primary => {
                exact = fields[9] == key;
                primary = false;
            }
            "uid" if !matches!(fields[1], "r" | "e" | "i") => {
                let value = decode_colon(fields[9]);
                if value.contains(['\r', '\n', '\0']) {
                    continue;
                }
                let parsed = mail_parser::MessageParser::default()
                    .parse(&format!("From: {value}\r\n\r\n").into_bytes())
                    .and_then(|m| {
                        m.from()
                            .and_then(|a| a.first())
                            .and_then(|a| a.address())
                            .map(str::to_owned)
                    });
                uid |= parsed.is_some_and(|address| address.eq_ignore_ascii_case(email));
            }
            _ => {}
        }
    }
    Listed {
        exact,
        valid,
        claims: uid,
    }
}

pub fn decode_colon(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut result = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"\\x")
            && i + 3 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 2..i + 4])
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            result.push(byte);
            i += 4;
            continue;
        }
        result.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&result).into_owned()
}

/// Split transport headers from the complete canonical MIME entity.
fn split_entity(raw: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let at = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| error("Malformed MIME headers"))?;
    let header = std::str::from_utf8(&raw[..at]).map_err(|_| error("Invalid MIME headers"))?;
    let mut outer = String::new();
    let mut content = String::new();
    let mut is_content = false;
    for line in header.split("\r\n") {
        if !line.starts_with([' ', '\t']) {
            is_content = line.to_ascii_lowercase().starts_with("content-");
        }
        let target = if is_content { &mut content } else { &mut outer };
        target.push_str(line);
        target.push_str("\r\n");
    }
    content.push_str("\r\n");
    let entity = [content.as_bytes(), &raw[at + 4..]].concat();
    Ok((outer.into_bytes(), entity))
}
fn multipart(
    kind: &str,
    protocol: &str,
    micalg: Option<&str>,
    first: &[u8],
    second: &[u8],
) -> Vec<u8> {
    let boundary = format!("flectar-{:032x}", rand::random::<u128>());
    let alg = micalg
        .map(|s| format!("; micalg=\"{s}\""))
        .unwrap_or_default();
    let mut out = format!("Content-Type: multipart/{kind}; protocol=\"{protocol}\"{alg}; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n").into_bytes();
    out.extend(first);
    out.extend(format!("\r\n--{boundary}\r\n").as_bytes());
    out.extend(second);
    out.extend(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

/// Every transport calls this immediately before uploading MIME. Queue-time
/// policy survives setting changes and application restarts without downgrade.
pub async fn protect_draft(
    db: &Db,
    account_id: i64,
    draft_id: i64,
    raw: Vec<u8>,
    recipients: Vec<Address>,
) -> Result<Vec<u8>> {
    protect_queued(&Gpg::default(), db, account_id, draft_id, raw, recipients).await
}
/// Whether [`protect_draft`] signed or encrypted `raw`. A message built here
/// is of neither kind before.
pub(crate) fn is_protected(raw: &[u8]) -> bool {
    use mail_parser::MimeHeaders;
    let headers = mail_parser::MessageParser::default().parse_headers(raw);
    headers.is_some_and(|headers| {
        headers
            .content_type()
            .is_some_and(|kind| matches!(kind.subtype(), Some("signed" | "encrypted")))
    })
}
async fn protect_queued(
    gpg: &Gpg,
    db: &Db,
    account_id: i64,
    draft_id: i64,
    raw: Vec<u8>,
    recipients: Vec<Address>,
) -> Result<Vec<u8>> {
    let (policy, sender) = db.read(move |conn| {
        let config = repo::accounts::get_config(conn, account_id)?.ok_or_else(|| error("Account not found"))?;
        use rusqlite::OptionalExtension;
        let payload: Option<String> = conn.query_row("SELECT payload FROM pending_actions WHERE message_id=?1 AND kind='send' AND state IN ('pending','inflight') ORDER BY id DESC LIMIT 1", [draft_id], |r| r.get(0)).optional()?;
        let policy = if let Some(payload) = payload {
            let payload: serde_json::Value = serde_json::from_str(&payload)?;
            match payload.get("mailSecurity") { Some(value) => serde_json::from_value(value.clone())?, None => config.settings.security }
        } else { config.settings.security };
        // The address the message goes out from, an alias or the account's
        // own, as queue_send checked it. Protection fails without one.
        let sender = conn.query_row("SELECT from_addr FROM messages WHERE id=?1", [draft_id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten().unwrap_or_default();
        Ok((policy, sender))
    }).await?;
    if !policy.enabled() {
        return Ok(raw);
    }
    gpg.protect(&raw, &policy, &sender, &recipients).await
}

impl Core {
    pub async fn set_mail_security(&self, account_id: i64, mut policy: MailSecurity) -> Result<()> {
        policy.validate()?;
        let config = self
            .db
            .read(move |conn| repo::accounts::get_config(conn, account_id))
            .await?
            .ok_or_else(|| error("Account not found"))?;
        Gpg::default()
            .preflight(&policy, &config.email, &[])
            .await?;
        self.db
            .write(move |conn| {
                let mut config = repo::accounts::get_config(conn, account_id)?
                    .ok_or_else(|| error("Account not found"))?;
                config.settings.security = policy;
                repo::accounts::set_settings(conn, account_id, &config.settings)?;
                Ok(())
            })
            .await
    }
}

pub fn without_bcc(raw: &[u8]) -> Result<Vec<u8>> {
    let at = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| error("Malformed message"))?;
    let mut result = Vec::new();
    let mut skip = false;
    for line in raw[..at].split(|b| *b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if !line.starts_with(b" ") && !line.starts_with(b"\t") {
            skip = line
                .get(..4)
                .is_some_and(|v| v.eq_ignore_ascii_case(b"bcc:"));
        }
        if !skip {
            result.extend(line);
            result.extend(b"\r\n");
        }
    }
    result.extend(b"\r\n");
    result.extend(&raw[at + 4..]);
    Ok(result)
}

/// Borrow the original MIME when no Bcc header needs removal before SMTP.
pub(crate) fn without_bcc_for_delivery(raw: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>> {
    let at = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| error("Malformed message"))?;
    if raw[..at].split(|b| *b == b'\n').any(|line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        line.get(..4)
            .is_some_and(|v| v.eq_ignore_ascii_case(b"bcc:"))
    }) {
        Ok(std::borrow::Cow::Owned(without_bcc(raw)?))
    } else {
        Ok(std::borrow::Cow::Borrowed(raw))
    }
}

pub struct OpenedMessage {
    pub text: String,
    pub status: String,
    /// Authenticated inner MIME, retained only in memory until explicit export.
    pub mime: Vec<u8>,
}
/// `data` with each line ending in CRLF.
fn crlf(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 32);
    for (i, &byte) in data.iter().enumerate() {
        if byte == b'\n' && (i == 0 || data[i - 1] != b'\r') {
            out.push(b'\r');
        }
        out.push(byte);
    }
    out
}
impl Gpg {
    /// Opens OpenPGP mail. `binding` is its sender's address and the key the
    /// user bound to that address, which makes a signature from that key the
    /// sender's own.
    pub async fn open_message(
        &self,
        raw: &[u8],
        binding: Option<(&str, &str)>,
    ) -> Result<OpenedMessage> {
        use mail_parser::MimeHeaders;
        if raw.len() > MAX_CRYPTO_BYTES {
            return Err(error("Message exceeds the 100 MiB OpenPGP limit"));
        }
        let mut entity = raw.to_vec();
        let mut encrypted = false;
        let mut signature = None;
        let mut unverified = None;
        for _ in 0..8 {
            if entity.starts_with(b"-----BEGIN PGP MESSAGE-----") {
                let (data, status) = self.run(&["--decrypt".into()], Some(&entity)).await?;
                if !authenticated_decryption(&status) {
                    return Err(error(
                        "Message integrity could not be verified; legacy unauthenticated encryption is not accepted",
                    ));
                }
                if let Some(fpr) = valid_signature(&status) {
                    signature = Some(fpr);
                } else if let Some(reason) = unverified_signature(&status) {
                    unverified = Some(reason);
                }
                encrypted = true;
                entity = data;
                continue;
            }
            let parsed = mail_parser::MessageParser::default()
                .parse(entity.as_slice())
                .ok_or_else(|| error("Malformed OpenPGP MIME message"))?;
            let root = parsed
                .parts
                .first()
                .ok_or_else(|| error("Missing MIME part"))?;
            let kind = root
                .content_type()
                .and_then(|ct| ct.subtype())
                .unwrap_or_default();
            let protocol = root
                .content_type()
                .and_then(|ct| ct.attribute("protocol"))
                .unwrap_or_default();
            if kind.eq_ignore_ascii_case("encrypted")
                && protocol.eq_ignore_ascii_case("application/pgp-encrypted")
            {
                let parts = root
                    .sub_parts()
                    .filter(|p| p.len() == 2)
                    .ok_or_else(|| error("Encrypted MIME must have two parts"))?;
                let control = &parsed.parts[parts[0] as usize];
                if !String::from_utf8_lossy(control.contents())
                    .lines()
                    .any(|line| line.trim() == "Version: 1")
                {
                    return Err(error("Unsupported encrypted MIME version"));
                }
                entity = parsed.parts[parts[1] as usize].contents().to_vec();
                continue;
            }
            if kind.eq_ignore_ascii_case("signed")
                && protocol.eq_ignore_ascii_case("application/pgp-signature")
            {
                let parts = root
                    .sub_parts()
                    .filter(|p| p.len() == 2)
                    .ok_or_else(|| error("Signed MIME must have two parts"))?;
                let signed = &parsed.parts[parts[0] as usize];
                // Checked with the CRLF line endings it was signed with
                // (RFC 3156 section 5). A mail store or a saved .eml file
                // can hold LF ones.
                let data = crlf(&entity[signed.offset_header as usize..signed.offset_end as usize]);
                let sig = &parsed.parts[parts[1] as usize];
                let file = tempfile::NamedTempFile::new()?;
                tokio::fs::write(file.path(), sig.contents()).await?;
                let (_, status) = self
                    .run(
                        &[
                            "--verify".into(),
                            file.path().to_string_lossy().into_owned(),
                            "-".into(),
                        ],
                        Some(&data),
                    )
                    .await?;
                signature = valid_signature(&status);
                if signature.is_none() {
                    unverified = unverified_signature(&status);
                    // Decrypted mail still opens, unverified, as unsigned
                    // mail does. Signed mail needs its signature checked.
                    if !encrypted {
                        return Err(match unverified {
                            Some(Unverified::MissingKey(_)) => {
                                error("The sender's public key is unavailable")
                            }
                            Some(Unverified::WeakHash { hash, .. }) => error(&format!(
                                "The digital signature uses {hash}, a hash algorithm that can be forged"
                            )),
                            _ => error("The digital signature could not be verified"),
                        });
                    }
                }
                entity = data;
                break;
            }
            break;
        }
        if !encrypted && signature.is_none() {
            return Err(error(
                "No supported OpenPGP/MIME content found. For signed mail, download the original .eml and open it from OpenPGP settings",
            ));
        }
        let parsed = mail_parser::MessageParser::default()
            .parse(entity.as_slice())
            .ok_or_else(|| error("Decrypted MIME could not be parsed"))?;
        // Read as other mail is, flowed paragraphs joined (RFC 3676), now
        // that the cryptography had the text as it was sent.
        let text = crate::mime::first_body_text(&parsed).unwrap_or_default();
        let attachment_count = parsed.attachments().count();
        let protection = if encrypted {
            "Decrypted; integrity verified."
        } else {
            "Not encrypted."
        };
        // A binding vouches only for a key that also names the sender, as
        // a key to encrypt to must (`validate_listing`). A key bound to
        // someone else's address, by mistake or by a crafted backup, never
        // makes mail from that address verified.
        let verified = match (&signature, binding) {
            (Some(fpr), Some((sender, bound))) if bound.eq_ignore_ascii_case(fpr) => {
                self.claims(fpr, sender).await
            }
            _ => false,
        };
        let signature_status = match signature {
            Some(fpr) if verified => format!("Valid signature from the verified key {fpr}."),
            Some(fpr) => format!(
                "Valid signature from {fpr}. The sender's identity has not been verified against this key."
            ),
            None => match unverified {
                Some(Unverified::MissingKey(key)) => format!(
                    "The signature's key {key} is not in your GnuPG keyring, so the signature was not checked; sender identity is unverified."
                ),
                Some(Unverified::Unchecked(key)) => format!(
                    "GnuPG could not check the signature from key {key}; sender identity is unverified."
                ),
                Some(Unverified::WeakHash { key, hash }) => format!(
                    "The signature from key {key} uses {hash}, a hash algorithm that can be forged, so it was ignored; sender identity is unverified."
                ),
                None => "No verified digital signature; sender identity is unverified.".to_owned(),
            },
        };
        Ok(OpenedMessage {
            text,
            status: format!(
                "{protection} {signature_status} {attachment_count} attachment(s); export the decrypted message to open them. Outer subject and addresses are not authenticated by this signature."
            ),
            mime: entity,
        })
    }
}
fn invalid_signature(status: &str) -> bool {
    status.lines().any(|s| {
        ["BADSIG", "EXPKEYSIG", "REVKEYSIG", "EXPSIG"]
            .iter()
            .any(|bad| {
                s.strip_prefix("[GNUPG:] ")
                    .and_then(|s| s.split_whitespace().next())
                    == Some(*bad)
            })
    })
}
fn valid_signature(status: &str) -> Option<String> {
    if invalid_signature(status) {
        return None;
    }
    status
        .lines()
        .filter_map(|s| s.strip_prefix("[GNUPG:] VALIDSIG "))
        .map(|s| s.split_whitespace().collect::<Vec<_>>())
        .find(|fields| fields.get(7).is_none_or(|hash| weak_hash(hash).is_none()))
        .and_then(|fields| {
            fingerprint(fields.get(9).or_else(|| fields.first()).copied()?, false).ok()
        })
}
/// A hash algorithm known to be weak, by its OpenPGP ID. RFC 9580 section 9.5
/// has signatures made with one count as none, as they can be forged, while
/// GnuPG rejects only MD5 by default.
fn weak_hash(id: &str) -> Option<&'static str> {
    match id {
        "1" => Some("MD5"),
        "2" => Some("SHA-1"),
        "3" => Some("RIPEMD-160"),
        _ => None,
    }
}
/// Why a signature didn't count, with the key it names. RFC 9580 section
/// 5.2.5 has such a signature ignored, not the message refused.
#[derive(Debug, PartialEq)]
enum Unverified {
    /// The key isn't in the keyring.
    MissingKey(String),
    /// GnuPG couldn't check it otherwise, as for an unsupported algorithm.
    Unchecked(String),
    /// It was made with a hash algorithm known to be weak.
    WeakHash { key: String, hash: &'static str },
}
/// The first signature that didn't count: one GnuPG couldn't check (ERRSIG),
/// or one made with a weak hash algorithm.
fn unverified_signature(status: &str) -> Option<Unverified> {
    status.lines().find_map(|line| {
        let (event, rest) = line.strip_prefix("[GNUPG:] ")?.split_once(' ')?;
        let fields: Vec<_> = rest.split_whitespace().collect();
        let (hash, fpr) = match event {
            "VALIDSIG" => (fields.get(7), fields.get(9)),
            "ERRSIG" => (fields.get(2), fields.get(6)),
            _ => return None,
        };
        let key = fpr
            .filter(|fpr| matches!(fpr.len(), 40 | 64))
            .or_else(|| fields.first())
            .filter(|key| key.bytes().all(|b| b.is_ascii_hexdigit()))?
            .to_ascii_uppercase();
        if let Some(hash) = hash.and_then(|hash| weak_hash(hash)) {
            Some(Unverified::WeakHash { key, hash })
        } else if event == "VALIDSIG" {
            None
        } else if fields.get(5) == Some(&"9") {
            Some(Unverified::MissingKey(key))
        } else {
            Some(Unverified::Unchecked(key))
        }
    })
}
impl Core {
    pub async fn open_openpgp_message(&self, message_id: i64) -> Result<OpenedMessage> {
        self.credentials.ask_again();
        let (detail, path, expected) = self
            .db
            .read(move |conn| {
                let detail = repo::messages::detail(conn, message_id)?;
                let path = repo::messages::get_row(conn, message_id)?.and_then(|r| r.raw_path);
                let config = repo::accounts::get_config(conn, detail.account_id)?
                    .ok_or_else(|| error("Account not found"))?;
                let expected = config
                    .settings
                    .security
                    .recipient_keys
                    .get(&detail.from.email.to_lowercase())
                    .cloned();
                Ok((detail, path, expected))
            })
            .await?;
        let raw = if let Some(path) = path {
            self.read_original(
                detail.account_id,
                message_id,
                &path,
                MAX_CRYPTO_BYTES,
                "OpenPGP message",
            )
            .await?
        } else if let Some(attachment) = detail.attachments.iter().find(|a| {
            a.filename
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case("encrypted.asc"))
        }) {
            let _held = self.hold_attachment(attachment.id);
            let path = self.get_attachment(attachment.id).await?;
            crate::file_io::read(path, MAX_CRYPTO_BYTES, "OpenPGP payload").await?
        } else {
            return Err(error(
                "Original MIME is unavailable. Download the original .eml from your provider and use Open message file in OpenPGP settings",
            ));
        };
        let binding = expected
            .as_deref()
            .map(|key| (detail.from.email.as_str(), key));
        Gpg::default().open_message(&raw, binding).await
    }
}

/// The codes of libgpg-error in the ERROR and FAILURE lines, each with the
/// program it came from.
fn error_codes(status: &str) -> impl Iterator<Item = (u32, u32)> + '_ {
    status.lines().filter_map(|line| {
        let event = line.strip_prefix("[GNUPG:] ")?;
        let mut fields = event.split_ascii_whitespace();
        if !matches!(fields.next(), Some("ERROR" | "FAILURE")) {
            return None;
        }
        // A name can follow the number, as in 11_BAD_PASSPHRASE.
        let value: u32 = fields.nth(1)?.split('_').next()?.parse().ok()?;
        Some(((value >> 24) & 0x7f, value & 0xffff))
    })
}

/// GnuPG's folder isn't there (GPG_ERR_ENOENT for the keyring in it).
fn no_home(status: &str) -> bool {
    status
        .lines()
        .filter(|line| line.starts_with("[GNUPG:] ERROR add_keyblock_resource "))
        .any(|line| error_codes(line).any(|(_, code)| code == 0x8000 | 81))
}

/// What to say of a call that failed. GnuPG's own messages can hold names,
/// addresses and files, so only its codes are read.
fn failure(status: &str) -> &'static str {
    const PINENTRY: u32 = 5;
    let any =
        |asked: fn(u32, u32) -> bool| error_codes(status).any(|(from, code)| asked(from, code));
    if no_home(status) {
        return "GnuPG has no folder for its keys and could not make one. Check GNUPGHOME and the rights of your home folder";
    }
    // Decrypting reports NO_SECKEY as well when the key only stayed locked,
    // so what came of the question for the passphrase goes first.
    if any(|_, code| matches!(code, 62 | 99 | 198)) || status.contains("MISSING_PASSPHRASE") {
        // GPG_ERR_TIMEOUT, GPG_ERR_CANCELED, GPG_ERR_FULLY_CANCELED
        "GnuPG's question was cancelled or timed out"
    } else if any(|from, code| from == PINENTRY || matches!(code, 85 | 86)) {
        // GPG_ERR_NO_PIN_ENTRY, GPG_ERR_PIN_ENTRY, or an error of a pinentry
        // for the terminal, which has none here
        if cfg!(target_os = "macos") {
            "GnuPG could not show its window for the passphrase. Install pinentry-mac and name it as pinentry-program in gpg-agent.conf"
        } else if cfg!(windows) {
            "GnuPG could not show its window for the passphrase. Install Gpg4win, or check pinentry-program in gpg-agent.conf"
        } else {
            "GnuPG could not show its window for the passphrase. Install a graphical pinentry such as pinentry-gnome3 or pinentry-qt, or check pinentry-program in gpg-agent.conf"
        }
    } else if any(|_, code| matches!(code, 11 | 87)) || status.contains("BAD_PASSPHRASE") {
        // GPG_ERR_BAD_PASSPHRASE, GPG_ERR_BAD_PIN
        "The passphrase or PIN is wrong"
    } else if status.contains("NO_SECKEY") || any(|_, code| code == 17) {
        "The private key is unavailable"
    } else if status.contains("NO_PUBKEY") {
        "The sender's public key is unavailable"
    } else {
        "GnuPG could not complete the operation. Check that the key is valid"
    }
}

fn authenticated_decryption(status: &str) -> bool {
    let has = |tag: &str| status.lines().any(|line| line == format!("[GNUPG:] {tag}"));
    let aead = status
        .lines()
        .filter_map(|s| s.strip_prefix("[GNUPG:] DECRYPTION_INFO "))
        .any(|s| s.split_whitespace().nth(2).is_some_and(|v| v != "0"));
    has("DECRYPTION_OKAY")
        && has("END_DECRYPTION")
        && (has("GOODMDC") || aead)
        && !has("BADMDC")
        && !has("DECRYPTION_FAILED")
}

fn decrypted_despite_exit_status(status: &str) -> bool {
    // Trying another anonymous recipient's ECDH key can make GnuPG exit 2
    // despite authenticated decryption, and so can a signature it couldn't
    // check. Ubuntu's GnuPG 2.4 also appends the generic GPG_ERR_GENERAL exit
    // status (source GPG = 2, code = 1).
    // Accept only this fallback status, never a specific operation failure,
    // and require a single complete, authenticated decryption with no bad
    // signature or malformed input.
    authenticated_decryption(status)
        && !invalid_signature(status)
        && status.lines().any(|line| {
            line == "[GNUPG:] NO_SECKEY 0000000000000000" || line.starts_with("[GNUPG:] ERRSIG ")
        })
        && ["[GNUPG:] BEGIN_DECRYPTION", "[GNUPG:] END_DECRYPTION"]
            .iter()
            .all(|tag| status.lines().filter(|line| line == tag).count() == 1)
        && generic_failure_only(status)
}

/// Checking a signature GnuPG couldn't check exits 2 as well.
fn unchecked_signature_only(status: &str) -> bool {
    !invalid_signature(status)
        && status
            .lines()
            .any(|line| line.starts_with("[GNUPG:] ERRSIG "))
        && generic_failure_only(status)
}

fn generic_failure_only(status: &str) -> bool {
    let last = status.lines().last();
    status.lines().all(|line| {
        match line
            .strip_prefix("[GNUPG:] ")
            .and_then(|event| event.split_ascii_whitespace().next())
        {
            Some("FAILURE") => line == "[GNUPG:] FAILURE gpg-exit 33554433" && last == Some(line),
            Some("ERROR" | "BADARMOR" | "NODATA" | "UNEXPECTED") => false,
            _ => true,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_parser::MimeHeaders;

    const ANONYMOUS_DECRYPTION: &str = "\
[GNUPG:] NO_SECKEY 0000000000000000
[GNUPG:] BEGIN_DECRYPTION
[GNUPG:] DECRYPTION_INFO 2 9 0
[GNUPG:] DECRYPTION_OKAY
[GNUPG:] GOODMDC
[GNUPG:] END_DECRYPTION
";

    #[test]
    fn accepts_authenticated_anonymous_recipient_despite_generic_exit_failure() {
        // GnuPG 2.2 and upstream 2.4 can exit 2 without a FAILURE status.
        assert!(decrypted_despite_exit_status(ANONYMOUS_DECRYPTION));
        // Ubuntu 24.04 backports the generic exit status to GnuPG 2.4.4.
        let ubuntu = format!("{ANONYMOUS_DECRYPTION}[GNUPG:] FAILURE gpg-exit 33554433\n");
        assert!(decrypted_despite_exit_status(&ubuntu));
        assert!(decrypted_despite_exit_status(
            &ubuntu.replace("DECRYPTION_INFO 2 9 0", "DECRYPTION_INFO 0 9 2")
        ));
    }

    #[test]
    fn anonymous_recipient_fallback_rejects_incomplete_or_failed_decryption() {
        for tag in [
            "NO_SECKEY 0000000000000000",
            "BEGIN_DECRYPTION",
            "DECRYPTION_OKAY",
            "GOODMDC",
            "END_DECRYPTION",
        ] {
            let incomplete = ANONYMOUS_DECRYPTION.replace(&format!("[GNUPG:] {tag}\n"), "");
            assert!(
                !decrypted_despite_exit_status(&format!(
                    "{incomplete}[GNUPG:] FAILURE gpg-exit 33554433\n"
                )),
                "{tag}"
            );
        }
        for failure in [
            "ERROR pkdecrypt_failed 33554449",
            "FAILURE decrypt 33554433",
            "FAILURE gpg-exit 33554449",
            "FAILURE gpg-exit",
            "BADMDC",
            "DECRYPTION_FAILED",
            "BADARMOR",
            "NODATA 3",
            "UNEXPECTED 0",
            "BADSIG key uid",
            "EXPKEYSIG key uid",
            "REVKEYSIG key uid",
            "EXPSIG key uid",
        ] {
            let status = format!(
                "{ANONYMOUS_DECRYPTION}[GNUPG:] {failure}\n[GNUPG:] FAILURE gpg-exit 33554433\n"
            );
            assert!(!decrypted_despite_exit_status(&status), "{failure}");
        }
        assert!(!decrypted_despite_exit_status(
            &ANONYMOUS_DECRYPTION.repeat(2)
        ));
        assert!(!decrypted_despite_exit_status(&format!(
            "[GNUPG:] FAILURE gpg-exit 33554433\n{ANONYMOUS_DECRYPTION}"
        )));
    }

    #[test]
    fn a_signature_gnupg_cannot_check_is_ignored_rather_than_fatal() {
        // As GnuPG 2.4.7 reports a signature whose key isn't in the keyring.
        let errsig = "[GNUPG:] NEWSIG\n[GNUPG:] ERRSIG B04A309AAC471041 22 10 00 1796674912 9 786AD9EAAF46997EF170AADCB04A309AAC471041\n[GNUPG:] NO_PUBKEY B04A309AAC471041\n";
        let exit = "[GNUPG:] FAILURE gpg-exit 33554433\n";
        let decrypted = format!(
            "[GNUPG:] BEGIN_DECRYPTION\n[GNUPG:] DECRYPTION_INFO 2 9 0\n{errsig}[GNUPG:] DECRYPTION_OKAY\n[GNUPG:] GOODMDC\n[GNUPG:] END_DECRYPTION\n{exit}"
        );
        assert!(decrypted_despite_exit_status(&decrypted));
        assert!(decrypted_despite_exit_status(&format!(
            "[GNUPG:] NO_SECKEY 0000000000000000\n{decrypted}"
        )));
        assert!(unchecked_signature_only(&format!("{errsig}{exit}")));
        assert_eq!(
            unverified_signature(errsig),
            Some(Unverified::MissingKey(
                "786AD9EAAF46997EF170AADCB04A309AAC471041".into()
            ))
        );
        // Without a fingerprint, the key ID names the key.
        assert_eq!(
            unverified_signature("[GNUPG:] ERRSIG B04A309AAC471041 22 8 00 1796674912 4 -\n"),
            Some(Unverified::Unchecked("B04A309AAC471041".into()))
        );
        for failure in [
            "BADSIG B04A309AAC471041 Alice",
            "EXPKEYSIG B04A309AAC471041 Alice",
            "REVKEYSIG B04A309AAC471041 Alice",
            "EXPSIG B04A309AAC471041 Alice",
            "ERROR verify.findkey 33554449",
            "BADARMOR",
            "NODATA 4",
        ] {
            let status = format!("{errsig}[GNUPG:] {failure}\n{exit}");
            assert!(!unchecked_signature_only(&status), "{failure}");
            let status = decrypted.replace(exit, &format!("[GNUPG:] {failure}\n{exit}"));
            assert!(!decrypted_despite_exit_status(&status), "{failure}");
        }
        assert!(!unchecked_signature_only(exit));
        assert!(!unchecked_signature_only(&format!(
            "{errsig}[GNUPG:] FAILURE verify 33554433\n{exit}"
        )));
        // Another signature that GnuPG could check still counts.
        let fpr = "A".repeat(40);
        assert_eq!(
            valid_signature(&format!(
                "{errsig}[GNUPG:] VALIDSIG {fpr} 2026-12-07 0 0 4 0 22 10 00 {fpr}\n"
            )),
            Some(fpr)
        );
    }

    #[test]
    fn a_failure_says_what_came_of_the_passphrase() {
        let window = "GnuPG could not show its window for the passphrase";
        let unavailable = "The private key is unavailable";
        let exit = "[GNUPG:] FAILURE gpg-exit 33554433\n";
        for (status, said) in [
            // A pinentry for the terminal, without a terminal
            (
                "[GNUPG:] PINENTRY_LAUNCHED 242 curses 1.3.3 - - :0 - 1000/1000 0\n[GNUPG:] FAILURE sign 83918950\n",
                window,
            ),
            // The same while decrypting
            (
                "[GNUPG:] NO_SECKEY 93D197F0123C77E7\n[GNUPG:] ERROR pkdecrypt_failed 83918950\n[GNUPG:] DECRYPTION_FAILED\n",
                window,
            ),
            // No pinentry at all
            ("[GNUPG:] FAILURE sign 67108949\n", window),
            // Cancelled
            (
                "[GNUPG:] FAILURE sign 83886179\n",
                "GnuPG's question was cancelled or timed out",
            ),
            // Wrong three times
            (
                "[GNUPG:] FAILURE sign 67108875\n",
                "The passphrase or PIN is wrong",
            ),
            (
                "[GNUPG:] FAILURE sign 100663383\n",
                "The passphrase or PIN is wrong",
            ),
            // No folder, and GnuPG could not make one
            (
                "[GNUPG:] ERROR add_keyblock_resource 33587281\n[GNUPG:] ERROR keydb_search 33554445\n",
                "GnuPG has no folder for its keys",
            ),
            // Another problem with the keyring, and a missing file elsewhere
            (
                "[GNUPG:] ERROR add_keyblock_resource 33554445\n[GNUPG:] ERROR other 33587281\n",
                "GnuPG could not complete the operation",
            ),
            // Only the public half is there
            ("[GNUPG:] ERROR keylist.getkey 17\n", unavailable),
            ("[GNUPG:] NO_SECKEY 93D197F0123C77E7\n", unavailable),
            (
                "[GNUPG:] NO_PUBKEY 93D197F0123C77E7\n",
                "The sender's public key is unavailable",
            ),
            ("", "GnuPG could not complete the operation"),
        ] {
            let status = format!("{status}{exit}");
            assert!(failure(&status).starts_with(said), "{status}");
        }
    }

    #[cfg(target_os = "linux")]
    fn list_keys_args() -> Vec<String> {
        vec!["--with-colons".into(), "--list-keys".into()]
    }

    /// GnuPG leaves its folder to be made when it runs with --no-options.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_first_use_makes_the_folder_of_gnupg() {
        let parent = tempfile::tempdir().unwrap();
        let home = parent.path().join(".gnupg");
        let gpg = Gpg {
            home: Some(home.clone()),
        };
        let keys = gpg.run_where(false, &list_keys_args(), None).await;
        let _ = std::process::Command::new("gpgconf")
            .arg("--homedir")
            .arg(&home)
            .args(["--kill", "all"])
            .status();
        // A line on the trust database can stand there without any key.
        assert!(!String::from_utf8(keys.unwrap().0).unwrap().contains("pub:"));
        assert!(home.is_dir());
    }

    /// The sandbox forgets the folder when the app closes.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_flatpak_makes_no_folder_of_gnupg() {
        let parent = tempfile::tempdir().unwrap();
        let home = parent.path().join(".gnupg");
        let gpg = Gpg {
            home: Some(home.clone()),
        };
        let refused = gpg.run_where(true, &list_keys_args(), None).await;
        let refused = refused.unwrap_err().to_string();
        assert!(refused.contains("The Flatpak can't reach"), "{refused}");
        assert!(!home.exists());
    }

    /// GnuPG makes only a folder of its usual name.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_folder_gnupg_does_not_make_is_named_as_the_reason() {
        let parent = tempfile::tempdir().unwrap();
        let home = parent.path().join("keys");
        let gpg = Gpg {
            home: Some(home.clone()),
        };
        let refused = gpg.run_where(false, &list_keys_args(), None).await;
        let refused = refused.unwrap_err().to_string();
        assert!(refused.contains("GnuPG has no folder"), "{refused}");
        assert!(!home.exists());
    }

    #[test]
    fn validates_fingerprints_and_bcc_folding() {
        assert!(!authenticated_decryption(
            "[GNUPG:] DECRYPTION_OKAY\n[GNUPG:] END_DECRYPTION\n"
        ));
        assert!(!authenticated_decryption(
            "[GNUPG:] DECRYPTION_OKAY\n[GNUPG:] GOODMDC\n[GNUPG:] END_DECRYPTION\n[GNUPG:] BADMDC\n"
        ));
        assert!(fingerprint("DEADBEEF", false).is_err());
        assert!(fingerprint(&"a".repeat(40), false).is_ok());
        assert!(fingerprint(&format!("--{}", "a".repeat(38)), false).is_err());
        let raw = b"From: a@example.org\r\nBcc: hidden@example.org,\r\n another@example.org\r\nSubject: x\r\nContent-Type: text/plain\r\n\r\nBcc: body text stays\r\n";
        let stripped = String::from_utf8(without_bcc(raw).unwrap()).unwrap();
        assert!(!stripped.contains("hidden@example.org"));
        assert!(!stripped.contains("another@example.org"));
        assert!(stripped.contains("Bcc: body text stays"));
        let (header, entity) = split_entity(raw).unwrap();
        assert!(!String::from_utf8_lossy(&header).contains("Content-Type"));
        assert!(entity.starts_with(b"Content-Type: text/plain\r\n\r\n"));
    }

    /// Mail from alice@example.org, opened with `key` bound to her address.
    fn from_alice(key: &str) -> Option<(&'static str, &str)> {
        Some(("alice@example.org", key))
    }

    /// Text, HTML and a forwarded message as the message builder writes
    /// them: 8bit, with format=flowed lines ending in spaces.
    fn eight_bit_message(text: &str) -> Vec<u8> {
        let forwarded = "From: carol@example.org\r\nSubject: Forwarded\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\nCafé au lait  \r\nFrom the café\r\n";
        crate::mime::build_message(&crate::mime::OutgoingMessage {
            from: Address {
                name: None,
                email: "alice@example.org".into(),
            },
            reply_to: None,
            to: &[],
            cc: &[],
            bcc: &[],
            subject: "Signed",
            body_text: text,
            body_html: Some("<p>Grüße aus Berlin</p>"),
            in_reply_to: None,
            references: &[],
            message_id: None,
            message_id_domain: "example.org",
            attachments: vec![
                crate::mime::OutgoingAttachment {
                    filename: "notes.txt".into(),
                    mime_type: "text/plain".into(),
                    bytes: "Notes  \n".as_bytes().to_vec(),
                },
                crate::mime::OutgoingAttachment {
                    filename: "forwarded.eml".into(),
                    mime_type: "message/rfc822".into(),
                    bytes: forwarded.as_bytes().to_vec(),
                },
            ],
            receipt_to: &[],
            importance: Default::default(),
        })
        .unwrap()
        .1
    }

    #[tokio::test]
    async fn signed_mail_survives_gateways_that_trim_lines() {
        let home = tempfile::tempdir().unwrap();
        let gpg = Gpg {
            home: Some(home.path().to_owned()),
        };
        let alice = generate(&gpg, "Alice <alice@example.org>").await;
        let policy = MailSecurity {
            signing_fingerprint: alice.clone(),
            sign_by_default: true,
            ..Default::default()
        };
        let paragraph = "A paragraph long enough to flow. ".repeat(6);
        let raw = eight_bit_message(&format!("Grüße aus Berlin. {paragraph}\n"));
        let signed = gpg
            .protect(&raw, &policy, "alice@example.org", &[])
            .await
            .unwrap();
        assert!(signed.is_ascii());
        // A gateway that trims whitespace at line ends leaves it valid.
        let trimmed = String::from_utf8(signed)
            .unwrap()
            .split("\r\n")
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\r\n");
        let opened = gpg
            .open_message(trimmed.as_bytes(), from_alice(&alice))
            .await
            .unwrap();
        assert!(opened.status.contains("verified key"), "{}", opened.status);
        assert!(
            opened.text.contains(paragraph.trim_end()),
            "{}",
            opened.text
        );
        assert!(opened.text.contains("Grüße"));
    }

    /// A key bound to an address makes a signature verified only when the
    /// key also names that address, as a key to encrypt to must.
    #[tokio::test]
    async fn a_binding_verifies_only_a_key_that_names_the_sender() {
        let home = tempfile::tempdir().unwrap();
        let gpg = Gpg {
            home: Some(home.path().to_owned()),
        };
        let alice = generate(&gpg, "Alice <alice@example.org>").await;
        let policy = MailSecurity {
            signing_fingerprint: alice.clone(),
            sign_by_default: true,
            ..Default::default()
        };
        let signed = gpg
            .protect(
                &eight_bit_message("Signed by Alice\n"),
                &policy,
                "alice@example.org",
                &[],
            )
            .await
            .unwrap();
        let opened = gpg.open_message(&signed, from_alice(&alice)).await.unwrap();
        assert!(opened.status.contains("verified key"), "{}", opened.status);

        // Her key bound to another address, as a crafted backup could bind
        // it, doesn't make mail from that address verified.
        let opened = gpg
            .open_message(&signed, Some(("boss@example.org", alice.as_str())))
            .await
            .unwrap();
        assert!(!opened.status.contains("verified key"), "{}", opened.status);
        assert!(
            opened
                .status
                .contains("has not been verified against this key"),
            "{}",
            opened.status
        );
    }

    #[test]
    fn smtp_borrows_mime_without_bcc_and_strips_bcc_when_present() {
        let plain = b"From: a@example.org\r\nSubject: x\r\n\r\nBody\r\n";
        assert!(matches!(
            without_bcc_for_delivery(plain).unwrap(),
            std::borrow::Cow::Borrowed(_)
        ));
        let hidden = b"From: a@example.org\r\nBcc: hidden@example.org\r\n\r\nBody\r\n";
        let stripped = without_bcc_for_delivery(hidden).unwrap();
        assert!(matches!(&stripped, std::borrow::Cow::Owned(_)));
        assert!(!stripped.windows(4).any(|window| window == b"Bcc:"));
    }
    #[test]
    fn rejects_revoked_expired_wrong_identity_and_untrusted_bindings() {
        let fpr = "A".repeat(40);
        let listing = format!(
            "pub:u:255:22:KEY:0:0::u:::scESC:\nfpr:::::::::{fpr}:\nuid:u::::::::Alice <alice@example.org>:\n"
        );
        assert!(validate_listing(&listing, &fpr, "alice@example.org", 'E').is_ok());
        assert!(validate_listing(&listing, &fpr, "mallory@example.org", 'E').is_err());
        assert!(
            validate_listing(
                &listing.replace("pub:u", "pub:r"),
                &fpr,
                "alice@example.org",
                'E'
            )
            .is_err()
        );
        assert!(
            validate_listing(
                &listing.replace(":KEY:0:0:", ":KEY:0:1:"),
                &fpr,
                "alice@example.org",
                'E'
            )
            .is_err()
        );
        assert!(
            valid_signature(&format!(
                "[GNUPG:] REVKEYSIG key uid\n[GNUPG:] VALIDSIG {fpr} 0 0 0 0 0 0 0 0 {fpr}\n"
            ))
            .is_none()
        );
    }
    #[test]
    fn signatures_with_weak_hashes_count_as_none() {
        let fpr = "A".repeat(40);
        let validsig = |hash: u8| {
            format!("[GNUPG:] VALIDSIG {fpr} 2026-12-07 1796674912 0 4 0 22 {hash} 00 {fpr}\n")
        };
        assert_eq!(valid_signature(&validsig(8)), Some(fpr.clone()));
        assert_eq!(unverified_signature(&validsig(8)), None);
        for (id, hash) in [(1, "MD5"), (2, "SHA-1"), (3, "RIPEMD-160")] {
            assert_eq!(valid_signature(&validsig(id)), None, "{hash}");
            assert_eq!(
                unverified_signature(&validsig(id)),
                Some(Unverified::WeakHash {
                    key: fpr.clone(),
                    hash
                })
            );
        }
        // A strong signature beside a weak one still counts.
        assert_eq!(
            valid_signature(&format!("{}{}", validsig(2), validsig(10))),
            Some(fpr)
        );
        // GnuPG refuses MD5 itself.
        assert_eq!(
            unverified_signature("[GNUPG:] ERRSIG B04A309AAC471041 1 1 00 1796674912 5 -\n"),
            Some(Unverified::WeakHash {
                key: "B04A309AAC471041".into(),
                hash: "MD5"
            })
        );
    }
    async fn generate(gpg: &Gpg, uid: &str) -> String {
        let args: Vec<String> = [
            "--pinentry-mode",
            "loopback",
            "--passphrase",
            "",
            "--quick-generate-key",
            uid,
            "ed25519",
            "sign",
            "1d",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let (_, status) = gpg.run(&args, None).await.unwrap();
        let fpr = status
            .lines()
            .find_map(|l| l.strip_prefix("[GNUPG:] KEY_CREATED "))
            .and_then(|s| s.split_whitespace().nth(1))
            .unwrap()
            .to_owned();
        let args: Vec<String> = [
            "--pinentry-mode",
            "loopback",
            "--passphrase",
            "",
            "--quick-add-key",
            &fpr,
            "cv25519",
            "encrypt",
            "1d",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        gpg.run(&args, None).await.unwrap();
        fpr
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn generation_uses_pinentry_and_creates_signing_and_encryption_keys() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        // Test-only pinentry implements the Assuan dialog protocol. The app
        // still uses its normal production command, with no passphrase args.
        let pinentry = home.path().join("test-pinentry");
        std::fs::write(&pinentry, "#!/bin/sh\nprintf 'OK ready\\n'\nwhile IFS= read -r line; do\n case \"$line\" in\n GETPIN*) printf 'D test-only-passphrase\\nOK\\n' ;;\n BYE*) printf 'OK\\n'; exit 0 ;;\n *) printf 'OK\\n' ;;\n esac\ndone\n").unwrap();
        std::fs::set_permissions(&pinentry, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            home.path().join("gpg-agent.conf"),
            format!("pinentry-program {}\n", pinentry.display()),
        )
        .unwrap();
        let gpg = Gpg {
            home: Some(home.path().to_owned()),
        };
        let key = gpg.generate_key("generated@example.org").await.unwrap();
        gpg.check_key(&key, "generated@example.org", true, 'S')
            .await
            .unwrap();
        gpg.check_key(&key, "generated@example.org", true, 'E')
            .await
            .unwrap();
        assert!(
            gpg.export_public_key(&key)
                .await
                .unwrap()
                .starts_with(b"-----BEGIN PGP PUBLIC KEY BLOCK-----")
        );
    }

    #[tokio::test]
    async fn queued_mail_from_an_alias_is_signed_for_the_alias() {
        async fn sign_with(db: &Db, key: String) {
            db.write(move |conn| {
                let mut config = repo::accounts::get_config(conn, 1)?.unwrap();
                config.settings.security = MailSecurity {
                    signing_fingerprint: key,
                    sign_by_default: true,
                    ..Default::default()
                };
                repo::accounts::set_settings(conn, 1, &config.settings)
            })
            .await
            .unwrap();
        }
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start(crate::config::Paths::for_tests(temp.path()))
            .await
            .unwrap();
        let home = tempfile::tempdir().unwrap();
        let gpg = Gpg {
            home: Some(home.path().to_owned()),
        };
        let alias_key = generate(&gpg, "Alias <alias@example.org>").await;
        let account_key = generate(&gpg, "Alice <alice@example.org>").await;
        core.db.write(|conn| {
            conn.execute_batch("INSERT INTO accounts(id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json) VALUES(1,'alice@example.org','gmail','oauth2','alice','imap.example.org',993,'smtp.example.org',465,0,'gmail','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}');
                INSERT OR IGNORE INTO sender_identities(account_id,email,is_primary,is_provider_default,verification_status,last_synced_at) VALUES(1,'alice@example.org',1,1,'accepted',0),(1,'alias@example.org',0,0,'accepted',0);")?;
            Ok(())
        }).await.unwrap();
        let draft = core
            .save_draft(crate::models::SaveDraftArgs {
                draft_id: None,
                account_id: 1,
                from: Some(Address {
                    name: None,
                    email: "alias@example.org".into(),
                }),
                to: vec![],
                cc: vec![],
                bcc: vec![],
                subject: "From the alias".into(),
                body_text: "Hello".into(),
                body_html: None,
                mode: "new".into(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                attachments: vec![],
                request_read_receipt: false,
                importance: Default::default(),
            })
            .await
            .unwrap();
        let raw = b"From: alias@example.org\r\nSubject: From the alias\r\nContent-Type: text/plain\r\n\r\nHello\r\n".to_vec();
        sign_with(&core.db, alias_key).await;
        let signed = protect_queued(&gpg, &core.db, 1, draft, raw.clone(), vec![])
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&signed).contains("multipart/signed"));
        // A key for the account's own address doesn't sign for the alias.
        sign_with(&core.db, account_key).await;
        assert!(
            protect_queued(&gpg, &core.db, 1, draft, raw, vec![])
                .await
                .is_err()
        );
    }

    /// Requires GnuPG, and never touches the developer's normal keyring.
    #[tokio::test]
    async fn openpgp_mime_roundtrip_and_tampering() {
        let home = tempfile::tempdir().unwrap();
        let gpg = Gpg {
            home: Some(home.path().to_owned()),
        };
        let alice = generate(&gpg, "Alice <alice@example.org>").await;
        let bob = generate(&gpg, "Bob <bob@example.org>").await;
        let recipients = vec![Address {
            name: None,
            email: "bob@example.org".into(),
        }];
        let raw = mail_builder::MessageBuilder::new()
            .from("alice@example.org")
            .to("bob@example.org")
            .subject("Visible subject")
            .text_body("Private message: café")
            .attachment("text/plain", "secret.txt", b"private attachment".to_vec())
            .write_to_vec()
            .unwrap();
        let mut policy = MailSecurity {
            signing_fingerprint: alice.clone(),
            sign_by_default: true,
            require_encryption: true,
            recipient_keys: BTreeMap::from([("bob@example.org".into(), bob.clone())]),
        };
        let protected = gpg
            .protect(&raw, &policy, "alice@example.org", &recipients)
            .await
            .unwrap();
        let wire = String::from_utf8_lossy(&protected);
        assert!(wire.contains("multipart/encrypted"));
        assert!(wire.contains("Visible subject"));
        assert!(!wire.contains("Private message"));
        assert!(!wire.contains("private attachment"));
        let mut corrupted = protected.clone();
        let armor = b"-----BEGIN PGP MESSAGE-----";
        let start = corrupted
            .windows(armor.len())
            .position(|w| w == armor)
            .unwrap()
            + armor.len();
        let pos = (start..corrupted.len())
            .find(|&i| corrupted[i].is_ascii_alphanumeric())
            .unwrap();
        corrupted[pos] = if corrupted[pos] == b'A' { b'B' } else { b'A' };
        assert!(
            gpg.open_message(&corrupted, from_alice(&alice))
                .await
                .is_err()
        );
        let opened = gpg
            .open_message(&protected, from_alice(&alice))
            .await
            .unwrap();
        assert!(opened.text.contains("café"));
        assert!(opened.status.contains("verified key"));
        let parsed = mail_parser::MessageParser::default()
            .parse(opened.mime.as_slice())
            .unwrap();
        let attachment = parsed.attachments().next().unwrap();
        assert_eq!(attachment.attachment_name(), Some("secret.txt"));
        assert_eq!(attachment.contents(), b"private attachment");
        // An independently imported recipient secret key can decrypt too.
        let (secret, _) = gpg
            .run(
                &["--armor".into(), "--export-secret-keys".into(), bob],
                None,
            )
            .await
            .unwrap();
        let other_home = tempfile::tempdir().unwrap();
        let receiver = Gpg {
            home: Some(other_home.path().to_owned()),
        };
        assert!(receiver.open_message(&protected, None).await.is_err());
        receiver.import_key(&secret).await.unwrap();
        receiver
            .import_key(&gpg.export_public_key(&alice).await.unwrap())
            .await
            .unwrap();
        assert!(
            receiver
                .open_message(&protected, None)
                .await
                .unwrap()
                .status
                .contains("has not been verified")
        );
        policy.require_encryption = false;
        let signed = gpg
            .protect(&raw, &policy, "alice@example.org", &recipients)
            .await
            .unwrap();
        assert!(gpg.open_message(&signed, from_alice(&alice)).await.is_ok());
        let tampered = String::from_utf8(signed)
            .unwrap()
            .replace("Private message", "Altered message");
        assert!(
            gpg.open_message(tampered.as_bytes(), from_alice(&alice))
                .await
                .is_err()
        );
        policy.require_encryption = true;
        policy.recipient_keys.clear();
        assert!(
            gpg.protect(&raw, &policy, "alice@example.org", &recipients)
                .await
                .is_err()
        );
        policy
            .recipient_keys
            .insert("bob@example.org".into(), alice);
        assert!(
            gpg.protect(&raw, &policy, "alice@example.org", &recipients)
                .await
                .is_err()
        );
        assert!(gpg.open_message(&raw, None).await.is_err());
    }

    #[tokio::test]
    async fn signed_mail_saved_with_lf_line_endings_still_verifies() {
        let home = tempfile::tempdir().unwrap();
        let gpg = Gpg {
            home: Some(home.path().to_owned()),
        };
        let alice = generate(&gpg, "Alice <alice@example.org>").await;
        let policy = MailSecurity {
            signing_fingerprint: alice.clone(),
            sign_by_default: true,
            ..Default::default()
        };
        let raw = b"From: alice@example.org\r\nTo: bob@example.org\r\nSubject: Lines\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nFirst line\r\nSecond line\r\n";
        let signed = gpg
            .protect(raw, &policy, "alice@example.org", &[])
            .await
            .unwrap();
        let lf = String::from_utf8(signed).unwrap().replace("\r\n", "\n");
        let opened = gpg
            .open_message(lf.as_bytes(), from_alice(&alice))
            .await
            .unwrap();
        assert!(opened.status.contains("verified key"), "{}", opened.status);
        assert!(opened.text.contains("Second line"));
        // A changed line still fails, LF or not.
        let altered = lf.replace("Second line", "Altered line");
        assert!(
            gpg.open_message(altered.as_bytes(), from_alice(&alice))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn expired_signer_never_releases_successfully_decrypted_plaintext() {
        let home = tempfile::tempdir().unwrap();
        let gpg = Gpg {
            home: Some(home.path().to_owned()),
        };
        let key = generate(&gpg, "Alice <alice@example.org>").await;
        let (encrypted, _) = gpg
            .run(
                &[
                    "--armor".into(),
                    "--trust-model".into(),
                    "always".into(),
                    "--local-user".into(),
                    key.clone(),
                    "--recipient".into(),
                    key,
                    "--sign".into(),
                    "--encrypt".into(),
                ],
                Some(b"Content-Type: text/plain\r\n\r\nPrivate message"),
            )
            .await
            .unwrap();
        // The test key expires after one day. GnuPG still decrypts at this
        // later time and reports EXPKEYSIG rather than a decryption failure.
        let future = (chrono::Utc::now().timestamp() + 2 * 24 * 60 * 60).to_string();
        let error = gpg
            .run(
                &["--faked-system-time".into(), future, "--decrypt".into()],
                Some(&encrypted),
            )
            .await
            .expect_err("an expired signature must fail closed");
        assert!(
            error
                .to_string()
                .contains("signature is invalid, expired, or revoked"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn decrypted_mail_whose_signing_key_is_missing_opens_unverified() {
        let home = tempfile::tempdir().unwrap();
        let gpg = Gpg {
            home: Some(home.path().to_owned()),
        };
        let alice = generate(&gpg, "Alice <alice@example.org>").await;
        let bob = generate(&gpg, "Bob <bob@example.org>").await;
        let recipients = vec![Address {
            name: None,
            email: "bob@example.org".into(),
        }];
        let mut policy = MailSecurity {
            signing_fingerprint: alice.clone(),
            sign_by_default: true,
            require_encryption: true,
            recipient_keys: BTreeMap::from([("bob@example.org".into(), bob.clone())]),
        };
        let raw = b"From: alice@example.org\r\nTo: bob@example.org\r\nSubject: Hi\r\nContent-Type: text/plain\r\n\r\nPrivate message\r\n";
        // Signed and then encrypted, as this app sends it, and both in one
        // OpenPGP message.
        let nested = gpg
            .protect(raw, &policy, "alice@example.org", &recipients)
            .await
            .unwrap();
        let (combined, _) = gpg
            .run(
                &[
                    "--armor".into(),
                    "--trust-model".into(),
                    "always".into(),
                    "--local-user".into(),
                    alice.clone(),
                    "--recipient".into(),
                    bob.clone(),
                    "--sign".into(),
                    "--encrypt".into(),
                ],
                Some(b"Content-Type: text/plain\r\n\r\nPrivate message\r\n"),
            )
            .await
            .unwrap();
        policy.require_encryption = false;
        let signed = gpg
            .protect(raw, &policy, "alice@example.org", &recipients)
            .await
            .unwrap();
        // Bob has his own key, and not Alice's.
        let (secret, _) = gpg
            .run(
                &["--armor".into(), "--export-secret-keys".into(), bob],
                None,
            )
            .await
            .unwrap();
        let other_home = tempfile::tempdir().unwrap();
        let receiver = Gpg {
            home: Some(other_home.path().to_owned()),
        };
        receiver.import_key(&secret).await.unwrap();
        for message in [&nested, &combined] {
            let opened = receiver.open_message(message, None).await.unwrap();
            assert!(opened.text.contains("Private message"));
            assert!(
                opened
                    .status
                    .contains(&format!("key {alice} is not in your GnuPG keyring")),
                "{}",
                opened.status
            );
            assert!(!opened.status.contains("Valid signature"));
        }
        // Signed mail alone has nothing to show without its signature.
        let error = receiver.open_message(&signed, None).await.err().unwrap();
        assert!(
            error.to_string().contains("public key is unavailable"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn sha1_signatures_are_ignored() {
        let home = tempfile::tempdir().unwrap();
        let gpg = Gpg {
            home: Some(home.path().to_owned()),
        };
        let alice = generate(&gpg, "Alice <alice@example.org>").await;
        let entity = b"Content-Type: text/plain\r\n\r\nPrivate message\r\n";
        let sha1 = |more: &[&str]| -> Vec<String> {
            [
                "--armor",
                "--digest-algo",
                "SHA1",
                "--local-user",
                alice.as_str(),
            ]
            .iter()
            .chain(more)
            .map(|arg| arg.to_string())
            .collect()
        };
        let (signature, _) = gpg
            .run(&sha1(&["--detach-sign"]), Some(entity))
            .await
            .unwrap();
        let signed = multipart(
            "signed",
            "application/pgp-signature",
            Some("pgp-sha1"),
            entity,
            &[
                b"Content-Type: application/pgp-signature\r\n\r\n",
                &signature[..],
            ]
            .concat(),
        );
        let error = gpg
            .open_message(&signed, from_alice(&alice))
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("uses SHA-1"), "{error}");
        // Decrypted mail opens, with the signature ignored.
        let (encrypted, _) = gpg
            .run(
                &sha1(&[
                    "--trust-model",
                    "always",
                    "--recipient",
                    alice.as_str(),
                    "--sign",
                    "--encrypt",
                ]),
                Some(entity),
            )
            .await
            .unwrap();
        let opened = gpg
            .open_message(&encrypted, from_alice(&alice))
            .await
            .unwrap();
        assert!(opened.text.contains("Private message"));
        assert!(
            opened.status.contains(&format!("key {alice} uses SHA-1")),
            "{}",
            opened.status
        );
        assert!(!opened.status.contains("Valid signature"));
    }
}
