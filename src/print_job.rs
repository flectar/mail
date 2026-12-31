//! Printing on the phones, whose browsers can't be asked to print a page. The app writes the PDF
//! itself, and the system's print window shows and prints it.

use crate::email_document::Pictures;
use crate::renderer::paper;
pub use flectar_print::{Paper, Unwritten};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// A message to print, as it was when printing was chosen.
pub struct PrintJob {
    pub(crate) title: String,
    /// The HTML of the lines above the message.
    pub(crate) head: String,
    pub(crate) message: String,
    pub(crate) pictures: Arc<Pictures>,
}

impl PrintJob {
    /// What the system calls the job, and suggests as the name of a PDF.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The message as a PDF for `paper`, and its number of pages. This takes a while, so it
    /// doesn't belong on a thread that draws. `cancelled` is asked again and again. Whether the
    /// message prints its `backgrounds` is for the system to say.
    pub fn write(
        &self,
        paper: Paper,
        backgrounds: bool,
        cancelled: impl Fn() -> bool,
    ) -> Result<(Vec<u8>, usize), Unwritten> {
        let width = paper.width_in_pixels();
        let mut parts = Vec::new();
        for html in [&self.head, &self.message] {
            if cancelled() {
                return Err(Unwritten::Cancelled);
            }
            parts.push(
                paper::lay_out(html, width, backgrounds, &self.pictures)
                    .map_err(Unwritten::Failed)?,
            );
        }
        let mut parts: Vec<_> = parts.iter_mut().map(paper::OnPaper::part).collect();
        flectar_print::write(&mut parts, paper, backgrounds, cancelled)
    }
}

/// Tells what went wrong, on any thread.
pub type Failed = Box<dyn FnOnce(String) + Send>;

/// The system's print window.
pub trait PrintHost: Send + Sync + 'static {
    /// Open the window for `job`. `failed` takes what goes wrong after that, unless the window
    /// says so itself.
    fn print(&self, job: PrintJob, failed: Failed) -> Result<(), String>;

    /// The message that was printed last isn't shown any more. A window that isn't open yet
    /// shouldn't come up over what is shown now.
    fn left(&self) {}
}

/// Numbers the prints where the window opens only after the PDF is written. The newest counts,
/// and those before it stop.
#[derive(Default)]
pub struct Newest(AtomicU64);

impl Newest {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// The number of a print that starts now.
    pub fn start(&self) -> u64 {
        self.0.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Stops the newest print too.
    pub fn stop(&self) {
        self.start();
    }

    /// Whether `print` still counts.
    pub fn is(&self, print: u64) -> bool {
        self.0.load(Ordering::Acquire) == print
    }
}

/// Lets one print window open at a time, so that a second tap doesn't take the job from the first.
#[derive(Default)]
pub struct Opening(Mutex<Option<Instant>>);

impl Opening {
    /// A window that hasn't opened by then never will.
    const LONGEST: Duration = Duration::from_secs(10);

    pub const fn new() -> Self {
        Self(Mutex::new(None))
    }

    /// Whether a window may open `now`. If so, others wait until [`Self::end`].
    pub fn begin(&self, now: Instant) -> bool {
        let mut since = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let busy = since.is_some_and(|since| now.duration_since(since) < Self::LONGEST);
        if !busy {
            *since = Some(now);
        }
        !busy
    }

    pub fn end(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

static HOST: OnceLock<Arc<dyn PrintHost>> = OnceLock::new();

/// Set the system's print window, once for the process and before the app starts.
pub fn install(host: Arc<dyn PrintHost>) {
    let _ = HOST.set(host);
}

pub(crate) fn host() -> Option<&'static dyn PrintHost> {
    HOST.get().map(Arc::as_ref)
}

#[cfg(test)]
mod tests {
    use super::*;

    const A4: Paper = Paper {
        width: 595.0,
        height: 842.0,
        left: 28.0,
        top: 28.0,
        right: 28.0,
        bottom: 28.0,
    };

    fn job(message: &str) -> PrintJob {
        PrintJob {
            title: "Plans".into(),
            head: "<body style=\"margin:0\"><div>From Ana</div></body>".into(),
            message: message.into(),
            pictures: Arc::default(),
        }
    }

    #[test]
    fn a_long_message_gets_more_pages_on_smaller_paper() {
        let job = job(&"<p>The harbour opens at seven.</p>".repeat(100));
        let (pdf, pages) = job.write(A4, true, || false).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(pages >= 3, "{pages}");
        let turned = Paper {
            width: A4.height,
            height: A4.width,
            ..A4
        };
        assert!(job.write(turned, true, || false).unwrap().1 > pages);
    }

    #[test]
    fn a_cancelled_job_stops() {
        let asked = std::cell::Cell::new(0);
        let written = job("<p>Hello</p>").write(A4, true, || {
            asked.set(asked.get() + 1);
            asked.get() == 3
        });
        assert_eq!(written.unwrap_err(), Unwritten::Cancelled);
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn only_the_newest_print_counts_until_its_message_is_left() {
        let newest = Newest::new();
        let first = newest.start();
        assert!(newest.is(first));
        let second = newest.start();
        assert!(!newest.is(first) && newest.is(second));
        let written = job("<p>Hello</p>").write(A4, true, || !newest.is(first));
        assert_eq!(written.unwrap_err(), Unwritten::Cancelled);
        newest.stop();
        assert!(!newest.is(second));
    }

    #[test]
    fn a_second_window_waits_until_the_first_is_open() {
        let opening = Opening::new();
        let now = Instant::now();
        assert!(opening.begin(now));
        assert!(!opening.begin(now + Duration::from_secs(1)));
        opening.end();
        assert!(opening.begin(now + Duration::from_secs(2)));
        // One that never opened doesn't stop the printing for good.
        assert!(opening.begin(now + Duration::from_secs(12)));
    }

    #[test]
    fn paper_without_room_is_refused() {
        let paper = Paper { left: 600.0, ..A4 };
        assert!(matches!(
            job("<p>Hello</p>").write(paper, true, || false),
            Err(Unwritten::Failed(_))
        ));
    }
}
