//! The system's print window (platform/ios/PrintMessage.m). It takes a PDF in memory, so none is
//! left behind in a file.
use crate::print_job::{Failed, Newest, Paper, PrintHost, PrintJob, Unwritten};
use std::ffi::{CString, c_char, c_void};

/// Apple leaves them out unless an app asks for them (`WKPreferences.shouldPrintBackgrounds`).
const BACKGROUNDS: bool = false;

/// Room for messages whose tables lie deep in one another.
const STACK_BYTES: usize = 8 * 1024 * 1024;

/// A centimeter, in points.
const EDGE: f32 = 28.35;

/// The window opens only after the PDF is written, which a long message takes some seconds for.
static NEWEST: Newest = Newest::new();

unsafe extern "C" {
    fn flectar_paper_size(width: *mut f64, height: *mut f64);
    fn flectar_print_pdf(
        title: *const c_char,
        bytes: *const c_void,
        length: usize,
        width: f64,
        height: f64,
    );
}

pub(super) struct PrintWindow;

impl PrintHost for PrintWindow {
    fn print(&self, job: PrintJob, failed: Failed) -> Result<(), String> {
        let print = NEWEST.start();
        std::thread::Builder::new()
            .name("flectar-print".into())
            .stack_size(STACK_BYTES)
            .spawn(move || {
                let shown =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| show(&job, print)))
                        .unwrap_or_else(|_| Err("the PDF writer ended with an error".into()));
                if let Err(error) = shown
                    && NEWEST.is(print)
                {
                    failed(error);
                }
            })
            .map(drop)
            .map_err(|error| error.to_string())
    }

    fn left(&self) {
        NEWEST.stop();
    }
}

fn show(job: &PrintJob, print: u64) -> Result<(), String> {
    let (mut width, mut height) = (0.0, 0.0);
    // SAFETY: writes both numbers, from the region the device is set to.
    unsafe { flectar_paper_size(&mut width, &mut height) };
    let paper = Paper {
        width: width as f32,
        height: height as f32,
        left: EDGE,
        top: EDGE,
        right: EDGE,
        bottom: EDGE,
    };
    let pdf = match job.write(paper, BACKGROUNDS, || !NEWEST.is(print)) {
        Ok((pdf, _)) => pdf,
        Err(Unwritten::Cancelled) => return Ok(()),
        Err(Unwritten::Failed(error)) => return Err(error),
    };
    if !NEWEST.is(print) {
        return Ok(());
    }
    let title = CString::new(job.title().replace('\0', "")).unwrap_or_default();
    // SAFETY: the bridge copies the title and the bytes before returning.
    unsafe {
        flectar_print_pdf(
            title.as_ptr(),
            pdf.as_ptr().cast(),
            pdf.len(),
            width,
            height,
        )
    };
    Ok(())
}
