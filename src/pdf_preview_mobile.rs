//! Mobile cannot spawn the desktop helper. Admit one job at a time, and keep
//! its permit until native code actually exits (not just until its caller times
//! out). Cancellation is cooperative: PDFium's document/page parsing and
//! individual render operations are not forcibly interruptible.
//! The engine stays loaded after first use; documents, bitmaps and input bytes
//! are dropped after each job, and only the job reads the document. No form
//! environment, JavaScript or XFA is started.
use super::{Shown, Size};
use pdfium_render::prelude::*;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::{
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

type Page = super::Page<Rgba8Pixel>;

pub(super) const MOBILE_EDGE: u32 = 2048;
const DEADLINE: Duration = Duration::from_secs(15);
/// How long a page waits for the job before it to stop. A page that is drawn
/// again for another size starts one job after another. What waits holds an open
/// file and no document, and leaves when its caller does.
const PATIENCE: Duration = Duration::from_secs(5);
static EPOCH: AtomicU64 = AtomicU64::new(0);
static SLOT: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
// Bindings own the dynamic library. They are initialized once, exclusively by
// the admitted worker, and remain alive for the process lifetime. We use the
// public raw bindings because the high-level bitmap API has no pause callback.
static ENGINE: OnceLock<Result<Box<dyn PdfiumLibraryBindings>, String>> = OnceLock::new();
/// Called on backgrounding and memory pressure, as well as by UI cancellation.
/// Does not kill a thread or pretend that a native parser has already stopped.
pub fn cancel_active() {
    EPOCH.fetch_add(1, Ordering::AcqRel);
}

fn library_path() -> Result<PathBuf, String> {
    #[cfg(mobile)]
    return crate::platform::pdfium_library();
    #[cfg(desktop)]
    std::env::var_os("FLECTAR_TEST_PDFIUM")
        .map(PathBuf::from)
        .ok_or_else(|| "Set FLECTAR_TEST_PDFIUM for the native integration test.".into())
}

struct Cancellation {
    cancelled: std::sync::atomic::AtomicBool,
    epoch: u64,
    deadline: Instant,
}
impl Cancellation {
    fn new() -> Self {
        Self {
            cancelled: false.into(),
            epoch: EPOCH.load(Ordering::Acquire),
            deadline: Instant::now() + DEADLINE,
        }
    }
    fn stopped(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
            || self.epoch != EPOCH.load(Ordering::Acquire)
            || Instant::now() >= self.deadline
    }
    fn check(&self) -> Result<(), String> {
        if self.stopped() {
            Err("PDF preview was cancelled or took too long. Download it to view locally.".into())
        } else {
            Ok(())
        }
    }
}
struct CancelOnDrop(Arc<Cancellation>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancelled.store(true, Ordering::Release);
    }
}

/// Draws page `index` of an opened PDF with the pixels it is shown with. The
/// worker reads the file itself.
pub(crate) async fn render(
    mut file: tokio::fs::File,
    index: u32,
    shown: Shown,
) -> Result<Page, String> {
    super::check(&mut file).await?;
    let document = file.into_std().await;
    run_job(PATIENCE, move |cancellation| {
        render_page(&super::read_document(document)?, index, shown, cancellation)
    })
    .await
}

async fn run_job(
    patience: Duration,
    work: impl FnOnce(&Cancellation) -> Result<Page, String> + Send + 'static,
) -> Result<Page, String> {
    let slot = SLOT.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(1)));
    let permit = tokio::time::timeout(patience, slot.clone().acquire_owned())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("The previous PDF preview is still stopping. Try again shortly.")?;
    let cancellation = Arc::new(Cancellation::new());
    let guard = CancelOnDrop(cancellation.clone());
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // A dedicated, low-priority thread avoids blocking either Slint or Tokio's
    // pool. There is never a second parser or a backlog of retained documents.
    std::thread::Builder::new()
        .name("pdf-preview".into())
        .stack_size(4 * 1024 * 1024)
        .spawn(move || {
            #[cfg(mobile)]
            crate::platform::lower_current_thread_priority();
            let result = work(&cancellation);
            drop(permit);
            let _ = sender.send(result);
        })
        .map_err(|e| format!("Could not start PDF preview: {e}"))?;
    let result = tokio::time::timeout(DEADLINE, receiver)
        .await
        .map_err(|_| {
            "This PDF page took too long to render. Download it to view locally.".to_string()
        })?
        .map_err(|_| "The PDF renderer could not finish this page.".to_string())?;
    drop(guard);
    result
}

// The callback borrows Cancellation for the synchronous Start/Continue call.
// It never calls PDFium again (the bindings hold a mutex), allocates, or panics.
unsafe extern "C" fn pause_now(pause: *mut IFSDK_PAUSE) -> FPDF_BOOL {
    unsafe { i32::from((&*((*pause).user.cast::<Cancellation>())).stopped()) }
}

struct Document<'a>(FPDF_DOCUMENT, &'a dyn PdfiumLibraryBindings);
impl Drop for Document<'_> {
    fn drop(&mut self) {
        unsafe {
            self.1.FPDF_CloseDocument(self.0);
        }
    }
}
struct NativePage<'a>(FPDF_PAGE, &'a dyn PdfiumLibraryBindings);
impl Drop for NativePage<'_> {
    fn drop(&mut self) {
        unsafe {
            self.1.FPDF_ClosePage(self.0);
        }
    }
}
struct Bitmap<'a>(FPDF_BITMAP, &'a dyn PdfiumLibraryBindings);
impl Drop for Bitmap<'_> {
    fn drop(&mut self) {
        unsafe {
            self.1.FPDFBitmap_Destroy(self.0);
        }
    }
}
struct Progress<'a>(FPDF_PAGE, &'a dyn PdfiumLibraryBindings);
impl Drop for Progress<'_> {
    fn drop(&mut self) {
        unsafe {
            self.1.FPDF_RenderPage_Close(self.0);
        }
    }
}

fn render_page(
    data: &[u8],
    index: u32,
    shown: Shown,
    cancellation: &Cancellation,
) -> Result<Page, String> {
    cancellation.check()?;
    let bindings = ENGINE
        .get_or_init(|| {
            let bindings = Pdfium::bind_to_library(library_path()?).map_err(|error| {
                tracing::error!(%error, "PDFium library bind failed");
                format!("The bundled PDF preview component could not be loaded: {error}")
            })?;
            // SAFETY: only this OnceLock initializer initializes this engine. The
            // owning bindings and loaded library outlive every native handle.
            unsafe {
                bindings.FPDF_InitLibrary();
            }
            Ok(bindings)
        })
        .as_ref()
        .map_err(Clone::clone)?
        .as_ref();
    cancellation.check()?;
    // SAFETY: all handles are checked before use, exclusively accessed by the
    // single admitted worker, and dropped in reverse dependency order. Input
    // bytes and caller-owned bitmap storage outlive their native handles.
    unsafe {
        let raw = bindings.FPDF_LoadMemDocument64(data, None);
        if raw.is_null() {
            return Err("Unable to open this PDF. It may be damaged or password protected.".into());
        }
        let document = Document(raw, bindings);
        cancellation.check()?;
        let count = bindings.FPDF_GetPageCount(document.0);
        if count <= 0 || index >= count as u32 {
            return Err("PDF page out of range.".into());
        }
        let raw = bindings.FPDF_LoadPage(document.0, index as i32);
        if raw.is_null() {
            return Err("Unable to read this PDF page.".into());
        }
        let page = NativePage(raw, bindings);
        cancellation.check()?;
        let size = Size::of_page(
            bindings.FPDF_GetPageWidthF(page.0),
            bindings.FPDF_GetPageHeightF(page.0),
            MOBILE_EDGE,
        )?;
        let (width, height) = size.pixels_within(shown, MOBILE_EDGE);
        let mut pixels = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
        pixels.make_mut_bytes().fill(255);
        // FPDFBitmap_BGRA = 4; stride is explicit and storage is at most 16 MiB.
        let raw = bindings.FPDFBitmap_CreateEx(
            width as i32,
            height as i32,
            4,
            pixels.make_mut_bytes().as_mut_ptr().cast(),
            (width * 4) as i32,
        );
        if raw.is_null() {
            return Err("Unable to allocate a PDF preview bitmap.".into());
        }
        let bitmap = Bitmap(raw, bindings);
        let mut pause = IFSDK_PAUSE {
            version: 1,
            NeedToPauseNow: Some(pause_now),
            user: std::ptr::from_ref(cancellation).cast_mut().cast(),
        };
        // FPDF_ANNOT | FPDF_RENDER_LIMITEDIMAGECACHE; no form fill environment
        // or document actions. Close progressive state even on cancellation.
        let progress = Progress(page.0, bindings);
        let mut status = bindings.FPDF_RenderPageBitmap_Start(
            bitmap.0,
            page.0,
            0,
            0,
            width as i32,
            height as i32,
            0,
            1 | 0x200,
            &mut pause,
        );
        while status == 1 {
            // FPDF_RENDER_TOBECONTINUED
            cancellation.check()?;
            status = bindings.FPDF_RenderPage_Continue(page.0, &mut pause);
        }
        cancellation.check()?;
        if status != 2 {
            return Err("Unable to finish rendering this PDF page.".into());
        }
        // Native bitmap no longer borrows pixels before returning their owner.
        drop(progress);
        drop(bitmap);
        for pixel in pixels.make_mut_bytes().as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        Ok(Page {
            pixels,
            size,
            count: count as u32,
            index,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    static TEST_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    #[test]
    fn cancellation_and_background_epoch_stop_native_callback() {
        let _test = TEST_GATE.lock().unwrap();
        let cancellation = Arc::new(Cancellation::new());
        assert!(!cancellation.stopped());
        drop(CancelOnDrop(cancellation.clone()));
        assert!(cancellation.stopped());
        let next = Cancellation::new();
        cancel_active();
        assert!(next.stopped());
    }
    #[test]
    fn cancelled_caller_cannot_start_a_second_native_worker() {
        let _test = TEST_GATE.lock().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (started, ready) = tokio::sync::oneshot::channel();
            let (release, blocked) = std::sync::mpsc::channel();
            let (finished, stopped) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(run_job(PATIENCE, move |cancellation| {
                started.send(()).unwrap();
                // Model a non-interruptible native parse without hanging a test.
                blocked.recv_timeout(Duration::from_secs(5)).unwrap();
                finished.send(cancellation.stopped()).unwrap();
                Err("native parser finished".into())
            }));
            ready.await.unwrap();
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            let refused = run_job(Duration::from_millis(20), |_| {
                panic!("a second worker must not be started")
            })
            .await;
            assert!(refused.unwrap_err().contains("still stopping"));
            // One that waits gets in once the parser has finished.
            let next = tokio::spawn(run_job(PATIENCE, |_| Err("recovered".into())));
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(!next.is_finished());
            release.send(()).unwrap();
            assert!(stopped.await.unwrap());
            assert_eq!(next.await.unwrap().unwrap_err(), "recovered");
        });
    }
    #[test]
    #[ignore = "requires FLECTAR_TEST_PDFIUM and FLECTAR_TEST_PDF; runs the actual mobile renderer on the host"]
    fn mobile_native_pages_and_rejection() {
        let _test = TEST_GATE.lock().unwrap();
        let path = std::env::var_os("FLECTAR_TEST_PDF").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let open = || tokio::fs::File::open(&path);
            let shown = |zoom, scale| Shown {
                zoom: super::super::Zoom::Set(zoom),
                scale,
            };
            for (index, shown, side) in [
                (0, shown(1.0, 1.0), 1024),
                (1, shown(1.0, 1.5), 1536),
                (0, shown(1.5, 2.0), MOBILE_EDGE),
            ] {
                let page = render(open().await.unwrap(), index, shown).await.unwrap();
                assert_eq!(page.count, 2);
                assert_eq!(page.index, index);
                let (width, height) = (page.pixels.width(), page.pixels.height());
                assert_eq!((width, height), (side, side));
                assert_eq!(page.size.width, 1024.0);
                let pixels = page.pixels.as_bytes();
                let center = (height as usize / 2 * width as usize + width as usize / 2) * 4;
                let expected = if index == 0 {
                    [26, 102, 204, 255]
                } else {
                    [204, 51, 26, 255]
                };
                for (a, b) in pixels[center..center + 4].iter().zip(expected) {
                    assert!(a.abs_diff(b) <= 1);
                }
                assert!(
                    pixels[..(width * height / 3 * 4) as usize]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|pixel| pixel[..3].iter().any(|v| *v < 230))
                        .count()
                        > 100,
                    "standard PDF font should render visible text"
                );
                if index == 0
                    && side == 1024
                    && let Some(path) = std::env::var_os("FLECTAR_TEST_PDF_RGBA")
                {
                    std::fs::write(path, pixels).unwrap();
                }
            }
            assert!(
                render(open().await.unwrap(), 9, shown(1.0, 1.0))
                    .await
                    .is_err()
            );
            let damaged = std::path::Path::new(&path).with_extension("damaged");
            std::fs::write(&damaged, b"%PDF-1.7 and nothing else").unwrap();
            let file = tokio::fs::File::open(&damaged).await.unwrap();
            let refused = render(file, 0, shown(1.0, 1.0)).await;
            std::fs::remove_file(&damaged).unwrap();
            assert!(refused.is_err());
            let cancelled = Cancellation::new();
            cancelled.cancelled.store(true, Ordering::Release);
            assert!(render_page(b"bad PDF", 0, shown(1.0, 1.0), &cancelled).is_err());
        });
    }
}
