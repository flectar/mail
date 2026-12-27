//! A sender's own logo beside its mail: Brand Indicators for Message
//! Identification (draft-brand-indicators-for-message-identification).
//!
//! A logo beside a name says the mail is really theirs, so three things have
//! to hold. A server this app knows to report on the mail it receives says
//! that the message passed DMARC for its From domain. The domain tells
//! everyone to turn away mail that fails it. And an authority certified that
//! the logo is the domain's. The draft lets a receiver show a logo that a
//! domain merely claims, but then anyone who registers a domain could show
//! anyone's logo, so those aren't shown.
//!
//! Looking for a logo tells the network which domain is asked about, and the
//! domain, which can give each recipient a subdomain of its own, that someone
//! here reads its mail. So it happens only when the user turned logos on, and
//! only for a message they open. What was found, that nothing was, and that a
//! server didn't answer are kept on this device, so that no sender can have
//! it ask again and again.

mod certificate;
mod fetch;
mod svg;

use crate::error::{CoreError, Result};
use crate::models::SenderVerification;
use crate::net::dns;
use crate::remote_images::{RemoteImageRule, shared_domain};
use certificate::{Chain, Refusal};
use rustls::pki_types::UnixTime;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{RwLock, RwLockReadGuard};
use url::Url;

const MAX_CERTIFICATE_BYTES: usize = 256 * 1024;
const MAX_LIST_BYTES: usize = 2 * 1024 * 1024;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a domain's records and certificate count, or that it has none,
/// before they are asked for again.
const KNOWN_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// After a server that didn't answer. The company runs it, and would see each
/// time that someone with its mail is online.
const FAILED_FOR: Duration = DAY;
/// How old lists of revoked certificates may be when a message is opened,
/// though some hold for months, and how long a logo may show before its
/// certificate is checked again.
const CHECKED_FOR: Duration = DAY;
/// How long a logo may show on lists that couldn't be brought up to date.
const LATE_FOR: Duration = Duration::from_secs(60 * 60);
/// What may be kept. A file is a few KB, a long list of revoked certificates
/// up to 2 MB.
const MAX_FILES: usize = 2_000;
const MAX_KEPT_BYTES: u64 = 32 * 1024 * 1024;

/// Held to write files, and alone to delete them all, so that a lookup still
/// on its way leaves none behind.
static FILES: RwLock<()> = RwLock::const_new(());

/// Held while a logo is looked up and kept.
pub(crate) async fn writing() -> RwLockReadGuard<'static, ()> {
    FILES.read().await
}

/// A certified logo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SenderLogo {
    /// Safe to draw.
    pub svg: String,
    /// When it has to be asked for again: its certificate may have expired
    /// or been revoked by then.
    pub valid_until: SystemTime,
}

/// The domain whose logo may show beside mail from `address`: where the same
/// check that lets a sender's remote images load names one. `None` also for
/// domains where anyone can have an address: the person who wrote isn't the
/// company that runs the service. And for mail that isn't from `one_sender`,
/// with several From fields or addresses (section 7.1 of the draft).
pub fn logo_domain(
    address: &str,
    one_sender: bool,
    verification: SenderVerification,
) -> Option<String> {
    if !one_sender {
        return None;
    }
    let sender = RemoteImageRule::for_sender(address, verification)?;
    let host = sender.domain();
    (dns::is_host_name(host) && !shared_domain(host) && !shared_domain(registered_domain(host)?))
        .then(|| host.to_owned())
}

/// The registered domain `host` is in, itself if it is one.
pub fn registered_domain(host: &str) -> Option<&str> {
    psl::domain_str(host)
}

/// The domain a mail's From address names, and the registered domain it is
/// in (its organizational domain), whose records count too.
#[derive(Clone, Copy)]
struct Sender<'a> {
    author: &'a str,
    organization: &'a str,
}

impl<'a> Sender<'a> {
    fn new(author: &'a str) -> Self {
        Self {
            author,
            organization: registered_domain(author).unwrap_or(author),
        }
    }

    /// The names a certificate for this sender's logo can have.
    fn names(&self) -> [&'a str; 2] {
        [self.author, self.organization]
    }

    /// The domains to read records of, the From address's own first.
    fn domains(&self) -> impl Iterator<Item = &'a str> + Send + use<'a> {
        let organization = (self.author != self.organization).then_some(self.organization);
        std::iter::once(self.author).chain(organization)
    }
}

/// What finding a logo takes from outside.
trait Source: Sync {
    fn now(&self) -> UnixTime;
    /// A name's texts, or `None` when they can't be asked for.
    fn texts(&self, name: String) -> impl Future<Output = Option<Vec<String>>> + Send;
    /// A certificate, or `None` when there is none at its address.
    fn certificate(&self, url: &Url) -> impl Future<Output = Result<Option<Vec<u8>>>> + Send;
    /// The list of revoked certificates all of `addresses` hold.
    fn list(&self, addresses: &[String]) -> impl Future<Output = Result<Vec<u8>>> + Send;
}

struct Internet;

impl Source for Internet {
    fn now(&self) -> UnixTime {
        UnixTime::now()
    }

    async fn texts(&self, name: String) -> Option<Vec<String>> {
        dns::texts(&name).await
    }

    async fn certificate(&self, url: &Url) -> Result<Option<Vec<u8>>> {
        fetch::bytes(url, MAX_CERTIFICATE_BYTES).await
    }

    async fn list(&self, addresses: &[String]) -> Result<Vec<u8>> {
        fetch::first_of(addresses, MAX_LIST_BYTES).await
    }
}

/// The certified logo of `domain` for a message the user opened, or `None`
/// when it has none. An error means it is worth asking again later.
pub(crate) async fn logo(cache: &Path, domain: &str) -> Result<Option<SenderLogo>> {
    // The device's resolver asks the network directly, which a proxy is
    // there to avoid.
    if !fetch::connects_directly(domain) {
        return Ok(known_logo(cache, domain).await);
    }
    look_up(cache, domain, &Internet).await
}

/// The logo of `domain` if this device has it already. Nothing is asked for.
pub(crate) async fn known_logo(cache: &Path, domain: &str) -> Option<SenderLogo> {
    kept_logo(cache, domain, UnixTime::now()).await
}

/// Whether a logo was found for the company `host` belongs to, by whichever
/// of its domains. Nothing is asked for.
pub(crate) async fn is_known_company(cache: &Path, host: &str) -> bool {
    let company = company_file(cache, Sender::new(host).organization);
    read_fresh(&company, KNOWN_FOR, 0).await.is_some()
}

async fn kept_logo(cache: &Path, domain: &str, now: UnixTime) -> Option<SenderLogo> {
    let sender = Sender::new(domain);
    let files = Files::new(cache, domain);
    let pem = read_fresh(&files.certificate, KNOWN_FOR, MAX_CERTIFICATE_BYTES).await?;
    let check = Check::new(&pem, &sender, now).ok()?;
    let lists = kept_lists(cache, &check.needed, KNOWN_FOR).await?;
    check.logo(&lists, CHECKED_FOR).ok()
}

async fn look_up(cache: &Path, domain: &str, source: &impl Source) -> Result<Option<SenderLogo>> {
    let sender = Sender::new(domain);
    let files = Files::new(cache, domain);
    let company = company_file(cache, sender.organization);
    if let Some(pem) = read_fresh(&files.certificate, KNOWN_FOR, MAX_CERTIFICATE_BYTES).await {
        // Checked again each time: it can expire or be revoked meanwhile.
        match checked_logo(cache, &pem, &sender, source).await? {
            Ok(logo) => {
                if read_fresh(&company, KNOWN_FOR, 0).await.is_none() {
                    write(&company, &[]).await;
                }
                return Ok(Some(logo));
            }
            Err(_) => {
                let _ = tokio::fs::remove_file(&files.certificate).await;
                // Another of the company's domains with a logo says so again
                // when it is asked about.
                let _ = tokio::fs::remove_file(&company).await;
            }
        }
    }
    if read_fresh(&files.nothing, KNOWN_FOR, 0).await.is_some()
        || read_fresh(&files.failed, FAILED_FOR, 0).await.is_some()
    {
        return Ok(None);
    }
    let location = match published(&sender, source).await? {
        Published::Certificate(location) => location,
        Published::Nothing => {
            write(&files.nothing, &[]).await;
            tidy(cache).await;
            return Ok(None);
        }
        Published::NoPolicy => {
            write(&files.failed, &[]).await;
            tidy(cache).await;
            return Ok(None);
        }
    };
    // The device is online, or the address wouldn't be known.
    let found = match fetched_logo(cache, &location, &sender, source).await {
        Ok(Some((pem, logo))) => {
            write(&files.certificate, &pem).await;
            write(&company, &[]).await;
            Some(logo)
        }
        Ok(None) => {
            write(&files.nothing, &[]).await;
            None
        }
        Err(error) => {
            tracing::debug!(%error, "a domain's logo can't be fetched");
            write(&files.failed, &[]).await;
            None
        }
    };
    tidy(cache).await;
    Ok(found)
}

/// Deletes everything kept about senders' logos.
pub(crate) async fn forget(cache: &Path) -> Result<()> {
    let _alone = FILES.write().await;
    match tokio::fs::remove_dir_all(cache).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// The certificate at `location` and the logo it proves for `sender`.
async fn fetched_logo(
    cache: &Path,
    location: &Url,
    sender: &Sender<'_>,
    source: &impl Source,
) -> Result<Option<(Vec<u8>, SenderLogo)>> {
    let Some(pem) = source.certificate(location).await? else {
        return Ok(None);
    };
    match checked_logo(cache, &pem, sender, source).await? {
        Ok(logo) => Ok(Some((pem, logo))),
        Err(reason) => {
            tracing::debug!(reason, "a domain's logo certificate was refused");
            Ok(None)
        }
    }
}

/// What a sender's records say about its logo.
#[derive(Debug, PartialEq, Eq)]
enum Published {
    /// Where its certificate is.
    Certificate(Url),
    /// It has none, or its records don't let one show.
    Nothing,
    /// The registered domain has no policy for forged mail. Its mail passed
    /// DMARC, so the answer may be wrong.
    NoPolicy,
}

/// Reads the sender's records (sections 7.1 and 7.2 of the draft). The
/// registered domain has to have a policy, also when the From domain has one
/// of its own (section 1).
async fn published(sender: &Sender<'_>, source: &impl Source) -> Result<Published> {
    let unread = || CoreError::Network("a domain's records can't be read".into());
    let mut has_policy = false;
    for domain in sender.domains() {
        let texts = source.texts(format!("_dmarc.{domain}")).await;
        match policy(&texts.ok_or_else(unread)?) {
            Some(Policy::TurnsAwayForgeries) => has_policy |= domain == sender.organization,
            Some(Policy::Other) => return Ok(Published::Nothing),
            None => {}
        }
    }
    if !has_policy {
        return Ok(Published::NoPolicy);
    }
    for domain in sender.domains() {
        let texts = source.texts(format!("default._bimi.{domain}")).await;
        let texts = texts.ok_or_else(unread)?;
        // The registered domain's record counts only for a subdomain without
        // one, not for one whose own record names no logo.
        if texts.iter().any(|text| tags(text, "BIMI1").is_some()) {
            return Ok(evidence(&texts).map_or(Published::Nothing, Published::Certificate));
        }
    }
    Ok(Published::Nothing)
}

/// A record's tags, in the form DMARC and BIMI share (RFC 7489 section 6.3).
/// `None` unless it starts with `version`.
fn tags<'a>(record: &'a str, version: &str) -> Option<Vec<(&'a str, &'a str)>> {
    let tags: Vec<_> = record
        .split(';')
        .filter_map(|tag| tag.split_once('='))
        .map(|(name, value)| (name.trim(), value.trim()))
        .collect();
    (*tags.first()? == ("v", version)).then_some(tags)
}

fn tag<'a>(tags: &[(&'a str, &'a str)], name: &str) -> Option<&'a str> {
    tags.iter()
        .find_map(|(found, value)| found.eq_ignore_ascii_case(name).then_some(*value))
}

/// The one record of `version` among a name's texts. Several count as none.
fn only_record<'a>(texts: &'a [String], version: &str) -> Option<Vec<(&'a str, &'a str)>> {
    let mut records = texts.iter().filter_map(|text| tags(text, version));
    let record = records.next()?;
    records.next().is_none().then_some(record)
}

/// What a domain asks others to do with mail that fails DMARC.
#[derive(Debug, PartialEq, Eq)]
enum Policy {
    /// All of it is turned away or filed as spam, for its subdomains too.
    /// BIMI requires that (section 7.1).
    TurnsAwayForgeries,
    Other,
}

/// The policy in the texts at a domain's `_dmarc` name, or `None` when it
/// publishes none.
fn policy(texts: &[String]) -> Option<Policy> {
    if !texts.iter().any(|text| tags(text, "DMARC1").is_some()) {
        return None;
    }
    let turns_away = only_record(texts, "DMARC1").is_some_and(|policy| {
        let strict = |value: &str| {
            value.eq_ignore_ascii_case("quarantine") || value.eq_ignore_ascii_case("reject")
        };
        // What a share of "reject" leaves out is still sent to spam (RFC 7489
        // section 6.6.4), and what one of "quarantine" does isn't.
        let quarantines = ["p", "sp"].iter().any(|name| {
            tag(&policy, name).is_some_and(|value| value.eq_ignore_ascii_case("quarantine"))
        });
        tag(&policy, "p").is_some_and(strict)
            && tag(&policy, "sp").is_none_or(strict)
            && (!quarantines || tag(&policy, "pct").is_none_or(|share| share == "100"))
            // A policy that is only being tried out (DMARCbis).
            && !tag(&policy, "t").is_some_and(|test| test.eq_ignore_ascii_case("y"))
    });
    Some(if turns_away {
        Policy::TurnsAwayForgeries
    } else {
        Policy::Other
    })
}

/// The address of the certificate in a domain's BIMI record. A record with
/// only a logo, or with neither, gives none, and neither does one without a
/// logo's address (section 7.3.1), though the certificate's own is shown.
fn evidence(texts: &[String]) -> Option<Url> {
    let record = only_record(texts, "BIMI1")?;
    let address = |name| {
        Url::parse(tag(&record, name)?)
            .ok()
            .filter(fetch::is_allowed)
    };
    address("l").and(address("a"))
}

/// A certificate that passed every check but whether it was revoked.
struct Check<'a> {
    chain: Chain,
    sender: &'a Sender<'a>,
    now: UnixTime,
    /// For each of its certificates, where the list of revoked ones is.
    needed: Vec<Vec<String>>,
}

impl<'a> Check<'a> {
    fn new(
        pem: &[u8],
        sender: &'a Sender<'a>,
        now: UnixTime,
    ) -> std::result::Result<Self, Refusal> {
        let chain = Chain::from_pem(pem).ok_or(Refusal::Invalid("it can't be read"))?;
        let needed = chain.revocation_lists(&sender.names(), now)?;
        Ok(Self {
            chain,
            sender,
            now,
            needed,
        })
    }

    /// The logo, for no longer than `most`.
    fn logo(&self, lists: &[Vec<u8>], most: Duration) -> std::result::Result<SenderLogo, Refusal> {
        let names = self.sender.names();
        let svg = self.chain.logo(&names, self.now, lists)?;
        let holds = self.chain.holds_for(&names, self.now, lists, most);
        Ok(SenderLogo {
            svg,
            valid_until: UNIX_EPOCH + Duration::from_secs(self.now.as_secs()) + holds,
        })
    }
}

/// The logo a certificate proves, or why it proves none. An error means that
/// couldn't be found out.
async fn checked_logo(
    cache: &Path,
    pem: &[u8],
    sender: &Sender<'_>,
    source: &impl Source,
) -> Result<std::result::Result<SenderLogo, &'static str>> {
    let check = match Check::new(pem, sender, source.now()) {
        Ok(check) => check,
        Err(refusal) => return refused(refusal),
    };
    if let Some(lists) = kept_lists(cache, &check.needed, CHECKED_FOR).await {
        match check.logo(&lists, CHECKED_FOR) {
            Ok(logo) => return Ok(Ok(logo)),
            Err(Refusal::ListsNeeded) => {}
            Err(refusal) => return refused(refusal),
        }
    }
    let mut lists = Vec::with_capacity(check.needed.len());
    for addresses in &check.needed {
        match source.list(addresses).await {
            Ok(list) => lists.push(list),
            Err(error) => {
                // The last ones will do for a while, if they still hold.
                let lists = kept_lists(cache, &check.needed, KNOWN_FOR).await;
                return lists
                    .and_then(|lists| check.logo(&lists, LATE_FOR).ok())
                    .map(Ok)
                    .ok_or(error);
            }
        }
    }
    let logo = check.logo(&lists, CHECKED_FOR);
    // Other domains' certificates use the same lists, so none is kept that
    // says nothing.
    if logo != Err(Refusal::ListsNeeded) {
        for (addresses, list) in check.needed.iter().zip(&lists) {
            write(&list_file(cache, addresses), list).await;
        }
    }
    logo.map_or_else(refused, |logo| Ok(Ok(logo)))
}

/// The lists kept for `needed`, when all are there and none is older than
/// `age`.
async fn kept_lists(cache: &Path, needed: &[Vec<String>], age: Duration) -> Option<Vec<Vec<u8>>> {
    let mut lists = Vec::with_capacity(needed.len());
    for addresses in needed {
        lists.push(read_fresh(&list_file(cache, addresses), age, MAX_LIST_BYTES).await?);
    }
    Some(lists)
}

fn refused<T>(refusal: Refusal) -> Result<std::result::Result<T, &'static str>> {
    match refusal {
        Refusal::Invalid(reason) => Ok(Err(reason)),
        Refusal::ListsNeeded => Err(CoreError::Network(
            "whether a logo's certificate was revoked isn't known".into(),
        )),
    }
}

/// Where a domain's certificate is kept, or that it has none, or that its
/// server failed.
struct Files {
    certificate: PathBuf,
    nothing: PathBuf,
    failed: PathBuf,
}

impl Files {
    fn new(cache: &Path, domain: &str) -> Self {
        let name = file_name(domain);
        Self {
            certificate: cache.join(format!("{name}.pem")),
            nothing: cache.join(format!("{name}.none")),
            failed: cache.join(format!("{name}.failed")),
        }
    }
}

/// Says that a logo is known for a domain in this registered one.
fn company_file(cache: &Path, organization: &str) -> PathBuf {
    cache.join(format!("{}.company", file_name(organization)))
}

fn list_file(cache: &Path, addresses: &[String]) -> PathBuf {
    cache.join(format!("{}.crl", file_name(&addresses.join(" "))))
}

fn file_name(of: &str) -> String {
    let digest = Sha256::digest(of.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn read_fresh(path: &Path, age: Duration, max_bytes: usize) -> Option<Vec<u8>> {
    let modified = tokio::fs::metadata(path).await.ok()?.modified().ok()?;
    // A file from the future is as good as none.
    if modified.elapsed().ok()? > age {
        return None;
    }
    let length = tokio::fs::metadata(path).await.ok()?.len();
    if length > max_bytes as u64 {
        return None;
    }
    tokio::fs::read(path).await.ok()
}

/// Keeps `bytes` for next time. Without it, they are only asked for again.
async fn write(path: &Path, bytes: &[u8]) {
    if let Some(folder) = path.parent() {
        let _ = tokio::fs::create_dir_all(folder).await;
    }
    if let Err(error) = tokio::fs::write(path, bytes).await {
        tracing::debug!(%error, "could not keep a logo's file");
    }
}

/// Drops the files that no longer count, and the oldest above the limit.
async fn tidy(cache: &Path) {
    let cache = cache.to_owned();
    let tidied = tokio::task::spawn_blocking(move || {
        let mut files: Vec<_> = std::fs::read_dir(&cache)?
            .filter_map(|file| {
                let file = file.ok()?;
                let about = file.metadata().ok()?;
                // One from the future counts for nothing either.
                let age = about.modified().ok()?.elapsed().unwrap_or(Duration::MAX);
                Some((age, about.len(), file.path()))
            })
            .collect();
        files.sort_unstable();
        let mut kept_bytes = 0;
        for (index, (age, bytes, path)) in files.into_iter().enumerate() {
            kept_bytes += bytes;
            if age > KNOWN_FOR || index >= MAX_FILES || kept_bytes > MAX_KEPT_BYTES {
                std::fs::remove_file(path)?;
            }
        }
        std::io::Result::Ok(())
    });
    if let Ok(Err(error)) = tidied.await {
        tracing::debug!(%error, "could not clear out old logos");
    }
}

#[cfg(test)]
mod tests;
