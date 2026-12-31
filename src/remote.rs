//! Bounded network provider for images embedded in email HTML.
//!
//! Embedded `data:` images are always available because they are already part
//! of the message. HTTP(S) loading is a separate, feature- and consent-gated
//! capability with strict byte/pixel budgets and public-address pinning.

use crate::email_document::EmbeddedPictures;
use crate::email_document::pictures::{Arrival, Coming};
use blitz_traits::net::{Body, Bytes, NetHandler, NetProvider, NetWaker, Request};
use image::{ImageDecoder, ImageFormat, ImageReader, Limits, metadata::Orientation};
#[cfg(feature = "remote-content")]
use reqwest::redirect::Policy;
use std::{
    collections::HashMap,
    io::Cursor,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};
#[cfg(feature = "remote-content")]
use std::{net::SocketAddr, time::Duration};
mod scheduler;
pub type ResourcePriorities = Arc<Mutex<std::collections::HashSet<(usize, u64)>>>;
pub fn reprioritize_images() {
    scheduler::shared().reprioritize();
}

#[cfg(feature = "remote-content")]
const MAX_REMOTE_RESOURCE_BYTES: usize = 5 * 1024 * 1024;
// CID images are already bounded to 8 MiB by the mail core. Keep the renderer
// in agreement so a valid embedded attachment is not rejected after it has
// been resolved to a data URI.
const MAX_EMBEDDED_RESOURCE_BYTES: usize = 8 * 1024 * 1024;
const MAX_IMAGE_DIMENSION: u32 = 4_096;
const MAX_IMAGE_PIXELS: u64 = 8 * 1024 * 1024;
// Photos from phones and tall pictures commonly exceed the general limits.
// JPEGs and the PNGs that aren't interlaced are made smaller while they are
// read, so larger ones are safe too.
const MAX_REDUCED_SOURCE_DIMENSION: u32 = 16_384;
const MAX_REDUCED_SOURCE_PIXELS: u64 = 64 * 1024 * 1024;
// Decoded images keep at most this many pixels, the memory of a 2048 x 2048
// image, and a width that fits the GPU renderer's image atlas.
const MAX_DECODED_WIDTH: u32 = 4096;
const MAX_DECODED_PIXELS: u64 = 2048 * 2048;
// A taller image is kept in strips of this many rows, about a screen, and only
// those that show take room in the renderers' image caches.
const MAX_STRIP_ROWS: u32 = 1024;
const MAX_DOCUMENT_BYTES: u64 = 20 * 1024 * 1024;
const MAX_DOCUMENT_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_DOCUMENT_REQUESTS: u8 = 64;
const MAX_TRACKED_DOCUMENTS: usize = 128;

pub(crate) fn image_decode_limits() -> blitz_dom::net::ImageDecodeLimits {
    blitz_dom::net::ImageDecodeLimits {
        max_source_dimension: MAX_IMAGE_DIMENSION,
        max_source_pixels: MAX_IMAGE_PIXELS,
        max_reduced_source_dimension: MAX_REDUCED_SOURCE_DIMENSION,
        max_reduced_source_pixels: MAX_REDUCED_SOURCE_PIXELS,
        max_alloc: MAX_IMAGE_PIXELS * 4,
        target_dimension: MAX_DECODED_WIDTH,
        target_pixels: MAX_DECODED_PIXELS,
        strip_rows: MAX_STRIP_ROWS,
    }
}

#[derive(Default)]
struct DocumentBudget {
    requests: u8,
    embedded_requests: u8,
    bytes: u64,
    pixels: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceState {
    Loading,
    Ready,
    Blocked,
    Failed,
    Limited,
}
pub type ResourceLedger = Arc<Mutex<HashMap<(usize, u64), ResourceState>>>;
pub fn resource_key(id: usize, url: &str) -> (usize, u64) {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hash);
    (id, hash.finish())
}
fn record(ledger: &ResourceLedger, id: usize, url: &str, state: ResourceState) {
    let mut map = ledger
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if map.len() >= 4096 {
        map.clear();
    }
    map.insert(resource_key(id, url), state);
}

fn forget_resource(ledger: &ResourceLedger, id: usize, url: &str) {
    ledger
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&resource_key(id, url));
}

struct LimitedImageProvider {
    ledger: ResourceLedger,
    #[cfg(feature = "remote-content")]
    allow_remote: bool,
    waker: Arc<dyn NetWaker>,
    scheduler: Arc<scheduler::Scheduler>,
    priorities: ResourcePriorities,
    budgets: Arc<Mutex<HashMap<usize, DocumentBudget>>>,
}

#[cfg(test)]
pub fn email_image_provider_tracked(
    waker: Arc<dyn NetWaker>,
    allow_remote: bool,
    ledger: ResourceLedger,
) -> Result<Arc<dyn NetProvider>, String> {
    email_image_provider_prioritized(waker, allow_remote, ledger, ResourcePriorities::default())
}

pub fn email_image_provider_prioritized(
    waker: Arc<dyn NetWaker>,
    allow_remote: bool,
    ledger: ResourceLedger,
    priorities: ResourcePriorities,
) -> Result<Arc<dyn NetProvider>, String> {
    #[cfg(not(feature = "remote-content"))]
    let _ = allow_remote;
    Ok(Arc::new(LimitedImageProvider {
        ledger,
        #[cfg(feature = "remote-content")]
        allow_remote: allow_remote && cfg!(feature = "remote-content"),
        waker,
        scheduler: scheduler::shared(),
        priorities,
        budgets: Arc::new(Mutex::new(HashMap::new())),
    }))
}

/// How the body of a request starts that tells of a file. No address does.
const IN_FILE: &str = "file:";

/// Tells [`load_embedded_image`] of the picture of `len` bytes at `path`.
fn file_reference(path: &std::path::Path, len: usize) -> String {
    // The core stores the paths as text.
    format!("{IN_FILE}{len}:{}", path.display())
}

/// The same for a picture that had to come. One that can't be had fails there
/// as a file that is gone.
fn arrived_reference(arrived: Option<(std::path::PathBuf, usize)>) -> String {
    let (path, len) = arrived.unwrap_or_default();
    file_reference(&path, len)
}

/// How a page waits for the picture that `arrival` tells of.
pub(crate) fn once_here(arrival: flectar_mail_core::pictures::Arrival) -> Coming {
    Arc::new(move || {
        let arrived = arrival.clone().wait();
        Box::pin(async { arrived.await.map(|picture| (picture.path, picture.len)) })
    })
}

/// Hands a document's requests on, those for a picture that its page holds with
/// the address it has there as their body, and those for one in a file with where
/// that is, once it's here. Their own is short.
struct EmbeddedImageProvider {
    pictures: Arc<EmbeddedPictures>,
    provider: Arc<dyn NetProvider>,
    ledger: Option<ResourceLedger>,
    /// Closes with the document, the only one that keeps this provider.
    document: tokio::sync::watch::Sender<()>,
}

impl EmbeddedImageProvider {
    /// Hands `request` on once the picture it's for has come. It takes no turn
    /// and none of its document's limits until then.
    fn fetch_once_here(
        &self,
        coming: Arrival,
        document_id: usize,
        mut request: Request,
        handler: Box<dyn NetHandler>,
    ) {
        let provider = Arc::clone(&self.provider);
        let ledger = self.ledger.clone();
        if let Some(ledger) = &ledger {
            let loading = ResourceState::Loading;
            record(ledger, document_id, request.url.as_str(), loading);
        }
        let mut document = self.document.subscribe();
        flectar_mail_core::tasks::spawn(async move {
            let arrived = tokio::select! {
                arrived = coming => Some(arrived),
                _ = document.changed() => None,
            };
            // Handed on, it's one that the document asks for just now.
            if let Some(ledger) = &ledger {
                forget_resource(ledger, document_id, request.url.as_str());
            }
            let Some(arrived) = arrived else {
                return;
            };
            request.body = Body::Bytes(arrived_reference(arrived).into());
            provider.fetch(document_id, request, handler);
        });
    }
}

/// Resolves once the document that sent `request` is gone.
async fn aborted(request: &Request) {
    while !request.signal.as_ref().is_some_and(|s| s.aborted()) {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

impl NetProvider for EmbeddedImageProvider {
    fn fetch(&self, document_id: usize, mut request: Request, handler: Box<dyn NetHandler>) {
        if let Some(address) = self.pictures.address(request.url.as_str()) {
            request.body = Body::Bytes(address);
        } else if let Some(file) = self.pictures.file(request.url.as_str()) {
            let reference = match file.coming.as_ref().map(|coming| coming()) {
                None => file_reference(&file.path, file.len),
                Some(mut coming) => {
                    let mut now = Context::from_waker(Waker::noop());
                    match coming.as_mut().poll(&mut now) {
                        Poll::Ready(arrived) => arrived_reference(arrived),
                        Poll::Pending => {
                            return self.fetch_once_here(coming, document_id, request, handler);
                        }
                    }
                }
            };
            request.body = Body::Bytes(reference.into());
        }
        self.provider.fetch(document_id, request, handler);
    }

    fn is_noop(&self) -> bool {
        self.provider.is_noop()
    }
}

/// `provider` for a document that names `pictures` by their short addresses.
/// `ledger` is where it writes what became of each image.
pub(crate) fn with_embedded_pictures(
    provider: Arc<dyn NetProvider>,
    ledger: Option<&ResourceLedger>,
    pictures: Option<Arc<EmbeddedPictures>>,
) -> Arc<dyn NetProvider> {
    match pictures {
        Some(pictures) => Arc::new(EmbeddedImageProvider {
            pictures,
            provider,
            ledger: ledger.cloned(),
            document: Default::default(),
        }),
        None => provider,
    }
}

/// The `data:` address a request is for, whole.
pub(crate) fn data_address(request: &Request) -> &str {
    match &request.body {
        Body::Bytes(address) => std::str::from_utf8(address).unwrap_or_default(),
        _ => request.url.as_str(),
    }
}

impl NetProvider for LimitedImageProvider {
    fn fetch(&self, document_id: usize, mut request: Request, handler: Box<dyn NetHandler>) {
        let decoded_width = blitz_dom::net::take_decoded_width(&mut request);
        let embedded = request.url.scheme() == "data";
        let permitted = (embedded
            && request
                .url
                .as_str()
                .get(..11)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:image/")))
            || {
                #[cfg(feature = "remote-content")]
                {
                    self.allow_remote && safe_remote_url_shape(&request.url)
                }
                #[cfg(not(feature = "remote-content"))]
                {
                    false
                }
            };
        // A document asks for a picture once, and again only for one whose size
        // it knows, to have it at the size it shows. That took its share of the
        // limits the first time. One from the web comes with its bytes, and its
        // server is never asked a second time.
        let kept = match &request.body {
            Body::Bytes(bytes) if !embedded => Some(bytes.clone()),
            _ => None,
        };
        // The first time may not be recorded as ready yet.
        let again = kept.is_some()
            || embedded
                && matches!(
                    self.ledger
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .get(&resource_key(document_id, request.url.as_str())),
                    Some(ResourceState::Loading | ResourceState::Ready)
                );
        // Rejected trackers must not spend the embedded-image allowance.
        if request.method != blitz_traits::net::http::Method::GET
            || !permitted
            || request.signal.as_ref().is_some_and(|s| s.aborted())
            || !(again || reserve_request(&self.budgets, document_id, embedded))
        {
            record(
                &self.ledger,
                document_id,
                request.url.as_str(),
                if permitted {
                    ResourceState::Limited
                } else {
                    ResourceState::Blocked
                },
            );
            self.waker.wake(document_id);
            return;
        }
        if !again {
            record(
                &self.ledger,
                document_id,
                request.url.as_str(),
                ResourceState::Loading,
            );
        }
        let ledger = self.ledger.clone();
        let waker = Arc::clone(&self.waker);
        let scheduler = self.scheduler.clone();
        let priorities = self.priorities.clone();
        let budgets = Arc::clone(&self.budgets);
        flectar_mail_core::tasks::spawn(async move {
            let started = crate::renderer::render_timings_enabled().then(std::time::Instant::now);
            let work = async {
                let permit = scheduler
                    .clone()
                    .acquire(
                        document_id,
                        request.url.as_str(),
                        embedded || kept.is_some(),
                        priorities,
                    )
                    .await;
                let queued = started.map(|start| start.elapsed());
                // Queueing behind other images must not consume the download
                // deadline. A newsletter can use all 64 request slots.
                let bytes = tokio::time::timeout(std::time::Duration::from_secs(16), async {
                    if let Some(bytes) = kept {
                        return Ok(bytes);
                    }
                    match request.url.scheme() {
                        "data" => load_embedded_image(&request).await.map(Bytes::from),
                        #[cfg(feature = "remote-content")]
                        "http" | "https" => load_http_image(&request).await.map(|mut bytes| {
                            // The document may keep them.
                            bytes.shrink_to_fit();
                            Bytes::from(bytes)
                        }),
                        _ => Err(ImageRejection::Failed),
                    }
                })
                .await
                .unwrap_or(Err(ImageRejection::Failed));
                if let Ok(bytes) = &bytes {
                    flectar_mail_core::mark(format_args!(
                        "picture read doc {document_id} bytes {} again {again}",
                        bytes.len()
                    ));
                }
                let bytes = match bytes {
                    Ok(bytes) => bytes,
                    Err(ImageRejection::Limited) => {
                        record(
                            &ledger,
                            document_id,
                            request.url.as_str(),
                            ResourceState::Limited,
                        );
                        waker.wake(document_id);
                        return None;
                    }
                    Err(ImageRejection::Failed) => return None,
                };
                if let (Some(start), Some(queued)) = (started, queued) {
                    eprintln!(
                        "email image: queue={:.2}ms transfer={:.2}ms bytes={}",
                        queued.as_secs_f64() * 1000.0,
                        start.elapsed().saturating_sub(queued).as_secs_f64() * 1000.0,
                        bytes.len()
                    );
                }
                let image_pixels = match validated_image_work(&bytes) {
                    Ok(pixels) => pixels,
                    Err(ImageRejection::Limited) => {
                        record(
                            &ledger,
                            document_id,
                            request.url.as_str(),
                            ResourceState::Limited,
                        );
                        waker.wake(document_id);
                        return None;
                    }
                    Err(ImageRejection::Failed) => return None,
                };
                // The byte permit is acquired before the image decoder can
                // allocate pixels. A cancelled waiter releases its slot; once
                // spawned, the blocking worker owns both permits until done.
                // Reading only the size of an image waits for no other.
                let decode_permit = match decode_bytes(&bytes, decoded_width) {
                    0 => None,
                    needed => Some(scheduler.acquire_decode_bytes(needed).await?),
                };
                let signal = request.signal.clone();
                let url = request.url.to_string();
                let ledger = ledger.clone();
                let decode_waker = waker.clone();
                // Decoding may block. Keep it off Tokio's async executor and
                // hold the work permit.
                flectar_mail_core::tasks::spawn_blocking(move || {
                    let _permit = permit;
                    let _decode_permit = decode_permit;
                    let decode_start = started.map(|_| std::time::Instant::now());
                    if signal.as_ref().is_some_and(|s| s.aborted()) {
                        return;
                    }
                    if again
                        || reserve_image(&budgets, document_id, bytes.len() as u64, image_pixels)
                    {
                        let decoded =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                let len = bytes.len();
                                flectar_mail_core::mark(format_args!(
                                    "decoding doc {document_id} bytes {len}"
                                ));
                                handler.bytes(url.clone(), bytes);
                                flectar_mail_core::mark(format_args!(
                                    "decoded doc {document_id} bytes {len}"
                                ));
                            }));
                        if signal.as_ref().is_some_and(|s| s.aborted()) {
                            // Navigation may abort while Blitz is decoding.
                            // Its old document receiver then drops the image;
                            // do not restore this URL to the shared ledger.
                            forget_resource(&ledger, document_id, &url);
                        } else {
                            record(
                                &ledger,
                                document_id,
                                &url,
                                if decoded.is_ok() {
                                    ResourceState::Ready
                                } else {
                                    ResourceState::Failed
                                },
                            );
                        }
                    } else {
                        if signal.as_ref().is_some_and(|s| s.aborted()) {
                            forget_resource(&ledger, document_id, &url);
                        } else {
                            record(&ledger, document_id, &url, ResourceState::Limited);
                        }
                    }
                    // Cover a navigation racing with the state write above:
                    // clear() aborts before it clears the ledger, so either
                    // this removal or clear() wins after the last old write.
                    if signal.as_ref().is_some_and(|s| s.aborted()) {
                        forget_resource(&ledger, document_id, &url);
                    }
                    // Blocking work is not aborted when its JoinHandle is
                    // dropped. Always wake after delivery, even if the async
                    // caller was cancelled while a decode was finishing.
                    decode_waker.wake(document_id);
                    if let Some(start) = decode_start {
                        eprintln!(
                            "email image decode + delivery: {:.2}ms",
                            start.elapsed().as_secs_f64() * 1000.0
                        );
                    }
                })
                .await
                .ok()
            };
            tokio::select! {
                _ = aborted(&request) => {},
                _ = work => {},
            }
            let mut states = ledger
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let key = resource_key(document_id, request.url.as_str());
            if request.signal.as_ref().is_some_and(|s| s.aborted()) {
                states.remove(&key);
            } else if states.get(&key) == Some(&ResourceState::Loading) {
                states.insert(key, ResourceState::Failed);
            }
            drop(states);
            waker.wake(document_id);
        });
    }
}

#[cfg(feature = "remote-content")]
async fn load_http_image(request: &Request) -> Result<Vec<u8>, ImageRejection> {
    if request
        .signal
        .as_ref()
        .is_some_and(|signal| signal.aborted())
    {
        return Err(ImageRejection::Failed);
    }
    let mut url = request.url.clone();
    let mut redirects = 0_u8;
    let response = loop {
        let client = pinned_public_client(&url)
            .await
            .ok_or(ImageRejection::Failed)?;
        let response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|_| ImageRejection::Failed)?;
        if !response.status().is_redirection() {
            break response;
        }
        if redirects >= 3 {
            return Err(ImageRejection::Failed);
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or(ImageRejection::Failed)?;
        url = url.join(location).map_err(|_| ImageRejection::Failed)?;
        redirects += 1;
    };
    consume_http_image(response, request.signal.as_ref()).await
}

/// The picture at `url` on the web, loaded as remote images in mail are: from public addresses
/// only, through the app's proxy, and within the same limits. For pictures a signature links,
/// which it keeps (#549), so those it can't show are left out.
#[cfg(feature = "remote-content")]
pub(crate) async fn load_picture(url: url::Url) -> Option<Vec<u8>> {
    let bytes = load_http_image(&Request::get(url)).await.ok()?;
    composer_shows(&bytes).then_some(bytes)
}

#[cfg(feature = "remote-content")]
async fn consume_http_image(
    mut response: reqwest::Response,
    signal: Option<&blitz_traits::net::AbortSignal>,
) -> Result<Vec<u8>, ImageRejection> {
    if !response.status().is_success() {
        return Err(ImageRejection::Failed);
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_REMOTE_RESOURCE_BYTES as u64)
    {
        return Err(ImageRejection::Limited);
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let media_type = content_type.split(';').next().unwrap_or("").trim();
    // Some image CDNs return generic or absent MIME types. Accept those only
    // after the raster decoder recognizes and validates the payload below.
    if !(media_type.starts_with("image/")
        || media_type.is_empty()
        || media_type == "application/octet-stream")
        || media_type.starts_with("image/svg")
    {
        return Err(ImageRejection::Failed);
    }

    let mut bytes = Vec::with_capacity(
        response
            .content_length()
            .unwrap_or(0)
            .min(MAX_REMOTE_RESOURCE_BYTES as u64) as usize,
    );
    while let Some(chunk) = response.chunk().await.map_err(|_| ImageRejection::Failed)? {
        if signal.is_some_and(|signal| signal.aborted()) {
            return Err(ImageRejection::Failed);
        }
        if bytes.len().saturating_add(chunk.len()) > MAX_REMOTE_RESOURCE_BYTES {
            return Err(ImageRejection::Limited);
        }
        bytes.extend_from_slice(&chunk);
    }
    validated_image_work(&bytes)?;
    Ok(bytes)
}

/// Resolve and pin public addresses before opening the connection. This
/// prevents a hostname or redirect from reaching loopback, LAN, link-local, or
/// metadata services through DNS rebinding.
///
/// Through a proxy, the proxy looks the name up and connects, so the request
/// leaves from the proxy's network, as a browser's would. Looking the name up
/// here as well would send the lookup past the proxy, so only an address in
/// the URL is checked.
#[cfg(feature = "remote-content")]
async fn pinned_public_client(url: &reqwest::Url) -> Option<reqwest::Client> {
    if !safe_remote_url_shape(url) {
        return None;
    }
    if let Some(proxy) =
        flectar_mail_core::net::proxy::http_proxy(flectar_mail_core::net::proxy::Owner::App, url)
    {
        return proxied_client(proxy);
    }
    let port = url.port_or_known_default()?;
    let (mut addresses, resolve_host): (Vec<SocketAddr>, Option<String>) = match url.host()? {
        url::Host::Domain(host) => (
            tokio::net::lookup_host((host, port)).await.ok()?.collect(),
            Some(host.to_owned()),
        ),
        url::Host::Ipv4(address) => (vec![SocketAddr::new(address.into(), port)], None),
        url::Host::Ipv6(address) => (vec![SocketAddr::new(address.into(), port)], None),
    };
    if addresses.is_empty()
        || addresses
            .iter()
            .any(|address| !flectar_mail_core::net::public_ip(address.ip()))
    {
        return None;
    }
    // Keep both address families so the HTTP connector can race/fall back
    // when IPv6 or one CDN endpoint is unreachable. Every address is vetted.
    addresses.sort_unstable();
    addresses.dedup();
    addresses.truncate(32);
    static CLIENTS: std::sync::OnceLock<Mutex<HashMap<String, reqwest::Client>>> =
        std::sync::OnceLock::new();
    let cache = CLIENTS.get_or_init(Default::default);
    let key = format!("{}|{}|{:?}", url.scheme(), url.host_str()?, addresses);
    if let Some(client) = cache.lock().ok()?.get(&key) {
        return Some(client.clone());
    }
    let mut builder = image_client_builder().no_proxy();
    if let Some(host) = resolve_host {
        builder = builder.resolve_to_addrs(&host, &addresses);
    }
    let client = builder.build().ok()?;
    let mut clients = cache.lock().ok()?;
    if clients.len() >= 32 {
        clients.clear();
    }
    clients.insert(key, client.clone());
    Some(client)
}

#[cfg(feature = "remote-content")]
fn image_client_builder() -> reqwest::ClientBuilder {
    flectar_mail_core::net::tls::client_builder()
        .user_agent("Flectar Mail bounded remote image loader/0.1")
        .connect_timeout(Duration::from_secs(4))
        .timeout(Duration::from_secs(12))
        .pool_max_idle_per_host(2)
        .pool_idle_timeout(Duration::from_secs(30))
        .redirect(Policy::none())
}

/// The client for images through `proxy`, one per proxy until the proxy
/// settings change.
#[cfg(feature = "remote-content")]
fn proxied_client(proxy: reqwest::Url) -> Option<reqwest::Client> {
    static CLIENTS: std::sync::OnceLock<Mutex<HashMap<String, reqwest::Client>>> =
        std::sync::OnceLock::new();
    let cache = CLIENTS.get_or_init(Default::default);
    let key = format!("{}|{proxy}", flectar_mail_core::net::proxy::generation());
    let mut clients = cache.lock().ok()?;
    if let Some(client) = clients.get(&key) {
        return Some(client.clone());
    }
    let client = image_client_builder()
        .proxy(reqwest::Proxy::all(proxy.as_str()).ok()?)
        .build()
        .ok()?;
    // A client of other settings, or another proxy, is done with.
    clients.clear();
    clients.insert(key, client.clone());
    Some(client)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageRejection {
    Failed,
    Limited,
}

fn load_data_image_checked(url: &str) -> Result<Vec<u8>, ImageRejection> {
    // Base64 overhead is 4/3; this pre-check bounds allocation even before
    // the streaming decoder sees the data.
    if url.len() > MAX_EMBEDDED_RESOURCE_BYTES.saturating_mul(2) {
        return Err(ImageRejection::Limited);
    }
    let data = data_url::DataUrl::process(url).map_err(|_| ImageRejection::Failed)?;
    if data.mime_type().type_ != "image" || data.mime_type().subtype == "svg+xml" {
        return Err(ImageRejection::Failed);
    }
    // Room for all of it at once, as growing step by step ends with up to
    // twice as much.
    let (kind, body) = url.split_once(',').unwrap_or_default();
    let kind = kind.trim_ascii_end().as_bytes();
    let is_base64 = kind
        .last_chunk::<6>()
        .is_some_and(|end| end.eq_ignore_ascii_case(b"base64"));
    let encoded = if is_base64 { body.len() } else { 0 };
    let mut bytes = Vec::with_capacity(encoded.div_ceil(4) * 3);
    data.decode(|part| {
        bytes.extend_from_slice(part);
        Ok::<_, std::convert::Infallible>(())
    })
    .map_err(|_| ImageRejection::Failed)?;
    if bytes.len() > MAX_EMBEDDED_RESOURCE_BYTES {
        return Err(ImageRejection::Limited);
    }
    Ok(bytes)
}

/// The picture that a `data:` request is for: from the address itself, or from
/// the file that [`file_reference`] told of.
async fn load_embedded_image(request: &Request) -> Result<Vec<u8>, ImageRejection> {
    let address = data_address(request);
    let Some((len, path)) = address
        .strip_prefix(IN_FILE)
        .and_then(|file| file.split_once(':'))
    else {
        return load_data_image_checked(address);
    };
    let len = len.parse().map_err(|_| ImageRejection::Failed)?;
    if len > MAX_EMBEDDED_RESOURCE_BYTES {
        return Err(ImageRejection::Limited);
    }
    if request.url.as_str().starts_with("data:image/svg+xml;") {
        return Err(ImageRejection::Failed);
    }
    let path = std::path::PathBuf::from(path);
    let read = tokio::task::spawn_blocking(move || read_picture_file(&path, len)).await;
    read.ok()
        .and_then(Result::ok)
        .flatten()
        .ok_or(ImageRejection::Failed)
}

/// The bytes of a picture's file. None for one with another length than `len`,
/// which isn't that picture any more.
fn read_picture_file(path: &std::path::Path, len: usize) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    if file.metadata()?.len() != len as u64 {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(len);
    file.take(len as u64).read_to_end(&mut bytes)?;
    Ok((bytes.len() == len).then_some(bytes))
}

/// The embedded picture at `url`, for the composer.
pub(crate) fn load_data_image(url: &str) -> Option<Vec<u8>> {
    load_data_image_checked(url)
        .ok()
        .filter(|bytes| composer_shows(bytes))
}

/// The composer reads its pictures one after another as it draws, without the
/// reader's budgets, so a PNG has to fit the general limits there.
fn composer_shows(bytes: &[u8]) -> bool {
    !blitz_dom::net::png_reads_in_rows(bytes)
        || ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png)
            .into_dimensions()
            .is_ok_and(|(width, height)| {
                width <= MAX_IMAGE_DIMENSION
                    && height <= MAX_IMAGE_DIMENSION
                    && u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS
            })
}

/// How much memory it takes to decode an image `width` pixels wide, in bytes.
/// A width of 0 stands for one whose size is read first, which takes none
/// unless it's small. What the limits admit may always be decoded, alone if
/// it's that large.
fn decode_bytes(bytes: &[u8], width: Option<u32>) -> u64 {
    let mut limits = image_decode_limits();
    let size_first = width == Some(0);
    if let Some(width) = width.filter(|width| *width > 0) {
        limits.target_dimension = width.min(limits.target_dimension);
    }
    match limits.working_bytes(bytes, size_first) {
        0 => 0,
        needed => (needed + bytes.len() as u64).min(scheduler::DECODE_BUDGET_BYTES),
    }
}

/// How many pixels an image keeps, if it's within the limits.
fn validated_image_work(bytes: &[u8]) -> Result<u64, ImageRejection> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| ImageRejection::Failed)?;
    let is_jpeg = reader.format() == Some(ImageFormat::Jpeg);
    let in_rows = blitz_dom::net::png_reads_in_rows(bytes);
    let (max_dimension, max_pixels) = if is_jpeg || in_rows {
        (MAX_REDUCED_SOURCE_DIMENSION, MAX_REDUCED_SOURCE_PIXELS)
    } else {
        (MAX_IMAGE_DIMENSION, MAX_IMAGE_PIXELS)
    };
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_dimension);
    limits.max_image_height = Some(max_dimension);
    limits.max_alloc = Some(MAX_IMAGE_PIXELS * 4);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|err| match err {
        image::ImageError::Limits(_) => ImageRejection::Limited,
        _ => ImageRejection::Failed,
    })?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(ImageRejection::Failed);
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or(ImageRejection::Limited)?;
    if width > max_dimension || height > max_dimension || pixels > max_pixels {
        return Err(ImageRejection::Limited);
    }
    // Charge the retained decoded pixels, rather than the source
    // pixels discarded by downsampling.
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let target = image_decode_limits().target_size_oriented((width, height), orientation);
    Ok(u64::from(target.0) * u64::from(target.1))
}

fn reserve_request(
    budgets: &Mutex<HashMap<usize, DocumentBudget>>,
    document_id: usize,
    embedded: bool,
) -> bool {
    // A panic in unrelated remote-image work must not turn every later image
    // request into a second panic. The counters remain conservative if a
    // poisoned lock is recovered.
    let mut budgets = budgets
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if budgets.len() >= MAX_TRACKED_DOCUMENTS && !budgets.contains_key(&document_id) {
        budgets.clear();
    }
    let budget = budgets.entry(document_id).or_default();
    let requests = if embedded {
        &mut budget.embedded_requests
    } else {
        &mut budget.requests
    };
    if *requests >= MAX_DOCUMENT_REQUESTS {
        return false;
    }
    *requests += 1;
    true
}

fn reserve_image(
    budgets: &Mutex<HashMap<usize, DocumentBudget>>,
    document_id: usize,
    bytes: u64,
    pixels: u64,
) -> bool {
    let mut budgets = budgets
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let budget = budgets.entry(document_id).or_default();
    let Some(total_bytes) = budget.bytes.checked_add(bytes) else {
        return false;
    };
    let Some(total_pixels) = budget.pixels.checked_add(pixels) else {
        return false;
    };
    if total_bytes > MAX_DOCUMENT_BYTES || total_pixels > MAX_DOCUMENT_PIXELS {
        return false;
    }
    budget.bytes = total_bytes;
    budget.pixels = total_pixels;
    true
}

#[cfg(feature = "remote-content")]
fn safe_remote_url_shape(url: &reqwest::Url) -> bool {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.host_str().is_none()
    {
        return false;
    }
    {
        let Some(port) = url.port_or_known_default() else {
            return false;
        };
        if !matches!((url.scheme(), port), ("http", 80) | ("https", 443)) {
            return false;
        }
    }
    match url.host() {
        Some(url::Host::Ipv4(address)) => flectar_mail_core::net::public_ip(address.into()),
        Some(url::Host::Ipv6(address)) => flectar_mail_core::net::public_ip(address.into()),
        Some(url::Host::Domain(_)) => true,
        None => false,
    }
}

#[cfg(feature = "remote-content")]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_budget_is_bounded() {
        let budgets = Mutex::new(HashMap::new());
        assert!(reserve_image(
            &budgets,
            7,
            MAX_DOCUMENT_BYTES,
            MAX_DOCUMENT_PIXELS
        ));
        assert!(!reserve_image(&budgets, 7, 1, 1));
        for _ in 0..MAX_DOCUMENT_REQUESTS {
            assert!(reserve_request(&budgets, 8, false));
        }
        assert!(!reserve_request(&budgets, 8, false));
        assert!(reserve_request(&budgets, 8, true));
    }

    #[test]
    #[cfg(feature = "remote-content")]
    fn remote_url_shape_rejects_credentials() {
        let url = reqwest::Url::parse("https://user:secret@example.com/pixel.png").unwrap();
        assert!(!safe_remote_url_shape(&url));
    }
    const PIXEL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    struct Counter(Arc<std::sync::atomic::AtomicUsize>);
    impl NetHandler for Counter {
        fn bytes(self: Box<Self>, _: String, _: Bytes) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    struct HeldDelivery {
        started: Arc<std::sync::atomic::AtomicBool>,
        release: Arc<std::sync::atomic::AtomicBool>,
    }

    impl NetHandler for HeldDelivery {
        fn bytes(self: Box<Self>, _: String, _: Bytes) {
            use std::sync::atomic::Ordering;
            self.started.store(true, Ordering::SeqCst);
            while !self.release.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    #[test]
    fn abort_during_delivery_cannot_restore_old_document_state() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let scheduler = scheduler::Scheduler::new(1, 1);
            let ledger = ResourceLedger::default();
            let provider = LimitedImageProvider {
                ledger: ledger.clone(),
                #[cfg(feature = "remote-content")]
                allow_remote: false,
                waker: Arc::new(|_| {}),
                scheduler: scheduler.clone(),
                priorities: ResourcePriorities::default(),
                budgets: Arc::default(),
            };
            let started = Arc::new(AtomicBool::new(false));
            let release = Arc::new(AtomicBool::new(false));
            let abort = blitz_traits::net::AbortController::default();
            let signal = abort.signal.clone();
            provider.fetch(
                9,
                Request::get(url::Url::parse(PIXEL).unwrap()).signal(signal),
                Box::new(HeldDelivery {
                    started: started.clone(),
                    release: release.clone(),
                }),
            );
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                while !started.load(Ordering::SeqCst) {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
            record(&ledger, 10, "new-document", ResourceState::Ready);
            abort.abort();
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                while ledger.lock().unwrap().contains_key(&resource_key(9, PIXEL)) {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
            release.store(true, Ordering::SeqCst);
            let next = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                scheduler
                    .clone()
                    .acquire(10, "next", true, ResourcePriorities::default()),
            )
            .await
            .unwrap();
            drop(next);
            let states = ledger.lock().unwrap();
            assert!(!states.contains_key(&resource_key(9, PIXEL)));
            assert_eq!(
                states.get(&resource_key(10, "new-document")),
                Some(&ResourceState::Ready)
            );
        });
    }

    #[test]
    fn queued_images_keep_their_download_deadline() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let scheduler = scheduler::Scheduler::new(1, 1);
            let held = scheduler
                .clone()
                .acquire(9, "held", true, ResourcePriorities::default())
                .await;
            let ledger = ResourceLedger::default();
            let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let (done, mut completions) = tokio::sync::mpsc::unbounded_channel();
            let provider = LimitedImageProvider {
                ledger: ledger.clone(),
                #[cfg(feature = "remote-content")]
                allow_remote: false,
                waker: Arc::new(move |_| {
                    let _ = done.send(());
                }),
                scheduler,
                priorities: ResourcePriorities::default(),
                budgets: Arc::default(),
            };
            provider.fetch(
                9,
                Request::get(url::Url::parse(PIXEL).unwrap()),
                Box::new(Counter(count.clone())),
            );
            // Deliberately longer than the production transfer deadline.
            tokio::time::sleep(std::time::Duration::from_secs(17)).await;
            assert_eq!(
                ledger.lock().unwrap().get(&resource_key(9, PIXEL)),
                Some(&ResourceState::Loading)
            );
            drop(held);
            tokio::time::timeout(std::time::Duration::from_secs(3), completions.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert_eq!(
                ledger.lock().unwrap().get(&resource_key(9, PIXEL)),
                Some(&ResourceState::Ready)
            );
        });
    }

    #[test]
    fn pixel_budget_covers_retained_downsampled_images() {
        for (width, height) in [(3000, 301), (301, 3000), (2049, 3), (17, 29)] {
            for format in [image::ImageFormat::Png, image::ImageFormat::Jpeg] {
                let mut bytes = Cursor::new(Vec::new());
                image::RgbImage::new(width, height)
                    .write_to(&mut bytes, format)
                    .unwrap();
                let budget = validated_image_work(bytes.get_ref()).unwrap();
                let source_bytes = u64::from(width) * u64::from(height) * 4;
                let needed = decode_bytes(bytes.get_ref(), None);
                assert!(needed >= source_bytes + budget * 4 + bytes.get_ref().len() as u64);
                let decoded = image_decode_limits().decode(bytes.get_ref()).unwrap();
                let retained = u64::from(decoded.pixel_width) * u64::from(decoded.pixel_height);
                assert!(
                    budget >= retained,
                    "{width}x{height} {format:?}: {budget} < {retained}"
                );
                assert!(budget <= u64::from(width) * u64::from(height));
            }
        }
    }

    #[test]
    fn full_resolution_phone_jpeg_is_admitted_and_downsampled() {
        let mut bytes = Cursor::new(Vec::new());
        image::RgbImage::new(4032, 3024)
            .write_to(&mut bytes, image::ImageFormat::Jpeg)
            .unwrap();

        let budget = validated_image_work(bytes.get_ref())
            .expect("a common 12 MP phone JPEG should fit the bounded JPEG path");
        let decoded = image_decode_limits().decode(bytes.get_ref()).unwrap();

        assert!(decoded.pixel_width <= MAX_DECODED_WIDTH);
        let retained = u64::from(decoded.pixel_width) * u64::from(decoded.pixel_height);
        assert!(retained <= MAX_DECODED_PIXELS);
        assert!(budget >= retained);
    }

    /// A decode counts for what it holds at the size it shows, and a photo
    /// whose size is asked for first for nothing.
    #[test]
    fn a_photo_takes_as_much_of_the_budget_as_its_size_on_screen() {
        let photo = |width, height| {
            let mut bytes = Cursor::new(Vec::new());
            image::RgbImage::new(width, height)
                .write_to(&mut bytes, image::ImageFormat::Jpeg)
                .unwrap();
            bytes.into_inner()
        };
        let phone = photo(4032, 3024);
        let file = phone.len() as u64;
        assert_eq!(decode_bytes(&phone, Some(0)), 0);
        // It comes at a quarter, as planes and as pixels.
        let quarter = 1008 * 756 * 3;
        assert_eq!(decode_bytes(&phone, Some(560)), 2 * quarter + file);

        // A progressive one keeps two bytes for each of its samples as well.
        let mut progressive = photo(3000, 2000);
        let file = progressive.len() as u64;
        let quarter = 750 * 500 * 3;
        assert_eq!(decode_bytes(&progressive, Some(400)), 2 * quarter + file);
        let frame = progressive.windows(2).position(|two| two == [0xFF, 0xC0]);
        progressive[frame.unwrap() + 1] = 0xC2;
        let coefficients = 2 * 3 * 3008 * 2000;
        let needed = decode_bytes(&progressive, Some(400));
        assert_eq!(needed, coefficients + 2 * quarter + file);
        assert!(needed * 2 < scheduler::DECODE_BUDGET_BYTES);

        // A small one is decoded right away.
        let small = photo(100, 100);
        let pixels = 100 * 100 * 8 * 2;
        assert_eq!(decode_bytes(&small, Some(0)), pixels + small.len() as u64);
        assert_eq!(decode_bytes(b"no image", None), 0);
    }

    /// The same PNG with a header that says it is interlaced.
    fn interlaced(mut png: Vec<u8>) -> Vec<u8> {
        png[28] = 1;
        let crc = !png[12..29].iter().fold(!0_u32, |crc, &byte| {
            (0..8).fold(crc ^ u32::from(byte), |crc, _| {
                (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
            })
        });
        png[29..33].copy_from_slice(&crc.to_be_bytes());
        png
    }

    #[test]
    fn tall_png_and_jpeg_are_admitted_and_kept_in_strips() {
        for format in [image::ImageFormat::Png, image::ImageFormat::Jpeg] {
            let mut bytes = Cursor::new(Vec::new());
            image::GrayImage::from_pixel(1047, 13_968, image::Luma([160]))
                .write_to(&mut bytes, format)
                .unwrap();

            let pixels = validated_image_work(bytes.get_ref())
                .expect("a tall PNG and a tall JPEG fit the limits");
            assert!(pixels <= MAX_DECODED_PIXELS);
            // The PNG is never held whole. The JPEG is, as half its width is
            // less than it keeps, with a byte for each pixel.
            let whole = match format {
                image::ImageFormat::Png => 0,
                _ => 1047 * 13_968,
            };
            let needed = decode_bytes(bytes.get_ref(), None);
            assert_eq!(needed, whole + pixels * 8 + bytes.get_ref().len() as u64);

            let decoded = image_decode_limits().decode(bytes.get_ref()).unwrap();
            assert_eq!((decoded.width, decoded.height), (1047, 13_968));
            assert!(
                decoded.pixel_width > 500,
                "{format:?} width {} should beat the old 307px clamp",
                decoded.pixel_width
            );
            assert!(decoded.pixel_width <= MAX_DECODED_WIDTH);
            assert_eq!(decoded.strips.len(), 8);
            assert!(
                decoded
                    .strips
                    .iter()
                    .all(|strip| strip.height <= MAX_STRIP_ROWS)
            );
            let retained = u64::from(decoded.pixel_width) * u64::from(decoded.pixel_height);
            assert!(retained <= MAX_DECODED_PIXELS);
            assert!(pixels >= retained);
        }
    }

    #[test]
    fn raster_limits_reject_oversized_dimensions_and_non_images() {
        let mut gif = Cursor::new(Vec::new());
        image::RgbaImage::new(1, MAX_IMAGE_DIMENSION + 1)
            .write_to(&mut gif, image::ImageFormat::Gif)
            .unwrap();
        assert_eq!(
            validated_image_work(gif.get_ref()).err(),
            Some(ImageRejection::Limited)
        );

        // A PNG over the larger limits, and an interlaced one over the general ones.
        let png = |height| {
            let mut png = Cursor::new(Vec::new());
            image::GrayImage::new(1, height)
                .write_to(&mut png, image::ImageFormat::Png)
                .unwrap();
            png.into_inner()
        };
        for limited in [
            png(MAX_REDUCED_SOURCE_DIMENSION + 1),
            interlaced(png(MAX_IMAGE_DIMENSION + 1)),
        ] {
            assert_eq!(
                validated_image_work(&limited).err(),
                Some(ImageRejection::Limited)
            );
        }

        assert_eq!(
            validated_image_work(b"<html>error</html>").err(),
            Some(ImageRejection::Failed)
        );
        assert_eq!(
            validated_image_work(&load_data_image(PIXEL).unwrap()).ok(),
            Some(1)
        );
    }
    #[test]
    fn the_composer_leaves_out_a_png_over_the_general_limits() {
        use base64::Engine as _;
        let shown = |width, height, format| {
            let mut bytes = Cursor::new(Vec::new());
            image::GrayImage::new(width, height)
                .write_to(&mut bytes, format)
                .unwrap();
            let data = base64::engine::general_purpose::STANDARD.encode(bytes.get_ref());
            load_data_image(&format!("data:image/any;base64,{data}")).is_some()
        };
        use image::ImageFormat::{Jpeg, Png};
        assert!(shown(1, MAX_IMAGE_DIMENSION, Png));
        assert!(!shown(1, MAX_IMAGE_DIMENSION + 1, Png));
        assert!(!shown(MAX_IMAGE_DIMENSION, 2049, Png));
        // As before, photos are made smaller there too.
        assert!(shown(8, MAX_IMAGE_DIMENSION + 1, Jpeg));
    }
    #[test]
    fn a_file_over_the_byte_limit_is_limited_and_not_failed() {
        use base64::Engine as _;
        let mut bytes = load_data_image(PIXEL).unwrap();
        let mut load = |length: usize| {
            bytes.resize(length, 0);
            let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
            load_data_image_checked(&format!("data:image/png;base64,{data}")).map(|_| ())
        };
        assert_eq!(load(MAX_EMBEDDED_RESOURCE_BYTES), Ok(()));
        for length in [
            MAX_EMBEDDED_RESOURCE_BYTES + 1,
            MAX_EMBEDDED_RESOURCE_BYTES * 2,
        ] {
            assert_eq!(load(length), Err(ImageRejection::Limited));
        }
        assert_eq!(
            load_data_image_checked("data:image/png;base64,%"),
            Err(ImageRejection::Failed)
        );
    }
    #[tokio::test]
    async fn a_picture_in_a_file_is_that_file_as_long_as_it_has_its_length() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("one: 2, é.png");
        let bytes = load_data_image(PIXEL).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let load = async |kind: &str, len: usize| {
            let address = format!("data:{kind};picture=1-2,");
            let mut request = Request::get(url::Url::parse(&address).unwrap());
            request.body = Body::Bytes(file_reference(&path, len).into());
            load_embedded_image(&request).await
        };
        assert_eq!(load("image/png", bytes.len()).await, Ok(bytes.clone()));
        for len in [0, bytes.len() - 1, bytes.len() + 1] {
            let loaded = load("image/png", len).await;
            assert_eq!(loaded, Err(ImageRejection::Failed), "{len}");
        }
        let loaded = load("image/png", MAX_EMBEDDED_RESOURCE_BYTES + 1).await;
        assert_eq!(loaded, Err(ImageRejection::Limited));
        let loaded = load("image/svg+xml", bytes.len()).await;
        assert_eq!(loaded, Err(ImageRejection::Failed));
        std::fs::remove_file(&path).unwrap();
        let loaded = load("image/png", bytes.len()).await;
        assert_eq!(loaded, Err(ImageRejection::Failed));
    }

    /// A message can write an address that looks like a short one.
    #[tokio::test]
    async fn an_address_of_the_senders_own_names_no_file() {
        let page = "<img src=\"data:image/png;picture=1-2,\">";
        let scanned = crate::email_document::ScannedHtml::new(page);
        assert!(scanned.pictures().is_none());
        let address = url::Url::parse("data:image/png;picture=1-2,").unwrap();
        // It holds no bytes, and the reader shows nothing for those.
        let loaded = load_embedded_image(&Request::get(address)).await;
        assert_eq!(loaded, Ok(Vec::new()));
        assert!(matches!(
            validated_image_work(&[]),
            Err(ImageRejection::Failed)
        ));
    }

    #[test]
    fn a_picture_in_the_page_takes_no_more_room_than_it_has_bytes() {
        use base64::Engine as _;
        let mut bytes = load_data_image(PIXEL).unwrap();
        bytes.resize(100_001, 7);
        let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let lines = data.as_bytes().chunks(76).map(str::from_utf8);
        let lines: Vec<_> = lines.map(Result::unwrap).collect();
        for (url, spare) in [
            (format!("data:image/png;base64,{data}"), 3),
            (format!("data:image/png; BASE64 ,{data}"), 3),
            (
                format!("data:image/png;base64,{}", lines.join("\r\n")),
                4000,
            ),
        ] {
            let loaded = load_data_image_checked(&url).unwrap();
            assert_eq!(loaded, bytes);
            assert!(loaded.capacity() <= bytes.len() + spare);
        }
        let percent: String = bytes.iter().map(|byte| format!("%{byte:02x}")).collect();
        let loaded = load_data_image_checked(&format!("data:image/png,{percent}")).unwrap();
        assert_eq!(loaded, bytes);
    }
    #[test]
    fn blocked_trackers_leave_embedded_budget_available_and_cancelled_requests_do_not_decode() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let ledger = ResourceLedger::default();
            let provider =
                email_image_provider_tracked(Arc::new(|_| {}), false, ledger.clone()).unwrap();
            for i in 0..64 {
                provider.fetch(
                    1,
                    Request::get(url::Url::parse(&format!("https://example.com/{i}.png")).unwrap()),
                    Box::new(Counter(count.clone())),
                );
            }
            provider.fetch(
                1,
                Request::get(url::Url::parse(PIXEL).unwrap()),
                Box::new(Counter(count.clone())),
            );
            let abort = blitz_traits::net::AbortController::default();
            let signal = abort.signal.clone();
            abort.abort();
            provider.fetch(
                2,
                Request::get(url::Url::parse(PIXEL).unwrap()).signal(signal),
                Box::new(Counter(count.clone())),
            );
            for _ in 0..100 {
                if count.load(std::sync::atomic::Ordering::SeqCst) > 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert_eq!(
                ledger.lock().unwrap().get(&resource_key(1, PIXEL)),
                Some(&ResourceState::Ready)
            );
        });
    }
    #[test]
    #[cfg(feature = "remote-content")]
    fn a_picture_the_document_kept_is_decoded_again_without_its_server() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let provider =
                email_image_provider_tracked(Arc::new(|_| {}), true, ResourceLedger::default())
                    .unwrap();
            // More often than a message may load pictures, from a name that
            // never leads to a server.
            let times = usize::from(MAX_DOCUMENT_REQUESTS) + 1;
            let address = url::Url::parse("https://pictures.invalid/a.png").unwrap();
            for _ in 0..times {
                let mut request = Request::get(address.clone());
                request.body = Body::Bytes(load_data_image(PIXEL).unwrap().into());
                provider.fetch(1, request, Box::new(Counter(count.clone())));
            }
            for _ in 0..1000 {
                if count.load(std::sync::atomic::Ordering::SeqCst) == times {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            panic!("{count:?} of {times} were decoded");
        });
    }
    #[test]
    #[cfg(feature = "remote-content")]
    fn production_url_and_ip_policy_cannot_be_disabled_in_tests() {
        for value in [
            "http://127.0.0.1/x",
            "http://10.0.0.1/x",
            "http://169.254.169.254/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "https://example.com:8443/a",
            "file:///tmp/pixel.png",
        ] {
            assert!(
                !safe_remote_url_shape(&url::Url::parse(value).unwrap()),
                "{value}"
            );
        }
        for value in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(
                !flectar_mail_core::net::public_ip(value.parse().unwrap()),
                "{value}"
            );
        }
        assert!(safe_remote_url_shape(
            &url::Url::parse("https://example.com/pixel.png").unwrap()
        ));
    }
    #[test]
    #[cfg(feature = "remote-content")]
    fn http_body_checks_content_type_status_bytes_and_abort() {
        use std::io::{Read, Write};
        // Only this transport fixture uses localhost; the provider and its
        // production resolver are tested separately with their policy intact.
        let failed = Err(ImageRejection::Failed);
        for (header, body, expected) in [
            (
                "200 OK\r\nContent-Type: image/png",
                load_data_image(PIXEL).unwrap(),
                Ok(()),
            ),
            (
                "200 OK\r\nContent-Type: application/octet-stream",
                load_data_image(PIXEL).unwrap(),
                Ok(()),
            ),
            ("200 OK", load_data_image(PIXEL).unwrap(), Ok(())),
            ("200 OK\r\nContent-Type: image/png", vec![1, 2, 3], failed),
            (
                "200 OK\r\nContent-Type: application/octet-stream",
                b"<svg/>".to_vec(),
                failed,
            ),
            ("404 Not Found\r\nContent-Type: image/png", vec![1], failed),
            ("200 OK\r\nContent-Type: text/html", vec![1], failed),
            ("200 OK\r\nContent-Type: image/svg+xml", vec![1], failed),
            (
                "200 OK\r\nContent-Type: image/png",
                vec![0; MAX_REMOTE_RESOURCE_BYTES + 1],
                Err(ImageRejection::Limited),
            ),
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut request = [0; 1024];
                let _ = stream.read(&mut request);
                write!(
                    stream,
                    "HTTP/1.1 {header}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                // The client hangs up on one it finds too large.
                let _ = stream.write_all(&body);
            });
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let actual = rt.block_on(async {
                let response = flectar_mail_core::net::tls::client_builder()
                    .no_proxy()
                    .timeout(std::time::Duration::from_secs(2))
                    .build()
                    .unwrap()
                    .get(format!("http://{addr}/pixel"))
                    .send()
                    .await
                    .unwrap();
                consume_http_image(response, None).await.map(|_| ())
            });
            // The connection closes with its runtime. Until then the server
            // waits for a client that reads no more.
            drop(rt);
            server.join().unwrap();
            assert_eq!(actual, expected, "{header}");
        }
    }
}
