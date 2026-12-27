//! Desktop uses a short-lived renderer process; mobile uses one bounded native
//! worker with cooperative cancellation. Both load only the packaged PDFium
//! library on first preview and return one bounded page. The app hands on the
//! opened file and holds neither its bytes nor a second copy of the page.
//! No PDF scripts, links, forms actions, or document attachments are executed.
//! The desktop renderer runs in a sandbox, built from Landlock and seccomp on
//! Linux, Apple's sandbox on macOS and an AppContainer on Windows.
use slint::SharedPixelBuffer;

pub(crate) const MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;
/// The longest side of a preview bitmap, for PDF pages and pictures alike.
pub(crate) const MAX_EDGE: u32 = 2880;
#[cfg(desktop)]
const MAGIC: &[u8; 4] = b"FPD2";
/// What every PDF file starts with.
const START: &[u8] = b"%PDF-";
/// The argument that starts the desktop executable as the PDF worker.
#[cfg(desktop)]
const WORKER: &str = "--render-pdf-page";

const TOO_LARGE: &str = "This file is too large to preview. Download it to view locally.";

/// A page is never see-through, so three bytes a pixel hold it. Phones draw
/// with Skia, which shares pixels of four bytes instead of copying them.
#[cfg(desktop)]
type Pixel = slint::Rgb8Pixel;
#[cfg(mobile)]
type Pixel = slint::Rgba8Pixel;

#[derive(Debug)]
pub(crate) struct Page<P = Pixel> {
    pub pixels: SharedPixelBuffer<P>,
    pub count: u32,
    pub index: u32,
}
impl Page {
    /// The page as the UI shows it. The picture keeps these pixels.
    pub(crate) fn image(&self) -> slint::Image {
        #[cfg(desktop)]
        return slint::Image::from_rgb8(self.pixels.clone());
        #[cfg(mobile)]
        return slint::Image::from_rgba8(self.pixels.clone());
    }
}

/// The pixels a page of `width` by `height` points is drawn with, as many as
/// `edge` allows.
fn pixels(width: f32, height: f32, edge: u32) -> Result<(u32, u32), String> {
    let (width, height) = (f64::from(width), f64::from(height));
    if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
        return Err("Invalid PDF page dimensions.".into());
    }
    let edge = f64::from(edge);
    let scale = edge / width.max(height);
    let side = |length: f64| (length * scale).round().clamp(1.0, edge) as u32;
    Ok((side(width), side(height)))
}

/// Whether a renderer may answer with a page of this size.
#[cfg(desktop)]
fn within_limits(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 || width > MAX_EDGE || height > MAX_EDGE {
        return Err("PDF page exceeds the preview pixel limit.".into());
    }
    Ok(())
}

/// Checks the opened file before PDFium sees it: it starts like a PDF and is
/// within the size limit, counted from the open file and not from its name.
/// The file is left at its start.
async fn check(file: &mut tokio::fs::File) -> Result<(), String> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let length = file.metadata().await.map_err(|e| e.to_string())?.len();
    if length > MAX_DOCUMENT_BYTES as u64 {
        return Err(TOO_LARGE.into());
    }
    let mut start = Vec::new();
    (&mut *file)
        .take(START.len() as u64)
        .read_to_end(&mut start)
        .await
        .map_err(|e| e.to_string())?;
    file.rewind().await.map_err(|e| e.to_string())?;
    if start != START {
        return Err("This file does not look like a PDF. Download it to view locally.".into());
    }
    Ok(())
}

/// Reads the document from a file that `check` let through. The renderer checks
/// what it reads once more, as the file can have changed since.
fn read_document(file: std::fs::File) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let length = file.metadata().map_or(0, |metadata| metadata.len());
    let limit = MAX_DOCUMENT_BYTES as u64 + 1;
    let mut data = Vec::with_capacity(length.min(limit) as usize + 1);
    file.take(limit)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() > MAX_DOCUMENT_BYTES {
        return Err(TOO_LARGE.into());
    }
    if !data.starts_with(START) {
        return Err("This file does not look like a PDF. Download it to view locally.".into());
    }
    Ok(data)
}

/// Draws page `index` of an opened PDF, which the renderer reads itself.
#[cfg(desktop)]
pub(crate) async fn render(mut file: tokio::fs::File, index: u32) -> Result<Page, String> {
    use tokio::io::AsyncReadExt;
    check(&mut file).await?;
    #[cfg(test)]
    if let Some(page) = stand_in::draw(index) {
        return page.await;
    }
    let document = file.into_std().await;
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let library = library_path(&executable)?;
    if !library.is_file() {
        return Err("The PDF preview component is missing from this installation. Download the file to view it locally.".into());
    }
    let page = index.to_string();
    // Do not pass credentials, profile paths, PATH or dynamic-loader
    // overrides to PDFium. The document is the worker's input, opened for
    // reading only, so the worker gets no file but this one and not its name.
    #[cfg(not(target_os = "windows"))]
    let mut child = tokio::process::Command::new(&executable)
        .args([WORKER, page.as_str()])
        .env_clear()
        .stdin(document)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| e.to_string())?;
    // Without its sandbox the worker doesn't start at all.
    #[cfg(target_os = "windows")]
    let mut child = windows_worker::Worker::spawn(
        &executable,
        &[&executable, &library],
        &[WORKER, page.as_str()],
        document,
    )
    .map_err(|error| {
        tracing::warn!(%error, "Could not start the sandboxed PDF renderer");
        "Unable to preview this PDF safely on this device. Download it to view locally.".to_string()
    })?;
    let work = async {
        let mut output = child.stdout.take().ok_or("Missing PDF output pipe")?;
        let mut header = [0u8; 16];
        output.read_exact(&mut header).await.map_err(|_| {
            "Unable to preview this PDF safely on this device. Download it to view locally."
                .to_string()
        })?;
        let number = |start| u32::from_le_bytes(header[start..start + 4].try_into().unwrap());
        let (count, width, height) = (number(4), number(8), number(12));
        if &header[..4] != MAGIC || count == 0 || index >= count {
            return Err("Invalid response from the PDF renderer.".into());
        }
        within_limits(width, height)?;
        let mut pixels = SharedPixelBuffer::<Pixel>::new(width, height);
        output
            .read_exact(pixels.make_mut_bytes())
            .await
            .map_err(|e| e.to_string())?;
        if !child.wait().await.map_err(|e| e.to_string())?.success() {
            return Err("The PDF renderer could not finish this page.".into());
        }
        Ok(Page {
            pixels,
            count,
            index,
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), work)
        .await
        .map_err(|_| {
            "This PDF page took too long to render. Download it to view locally.".to_string()
        })?
}

#[cfg(any(test, mobile))]
#[path = "pdf_preview_mobile.rs"]
mod mobile;
#[cfg(target_os = "windows")]
#[path = "pdf_preview_windows.rs"]
mod windows_worker;
#[cfg(mobile)]
pub use mobile::cancel_active;
#[cfg(mobile)]
pub(crate) use mobile::render;

/// Called by the thin desktop launcher BEFORE PlatformContext or the UI exists.
/// The reserved argument alone enables the worker, and the page's index follows it.
/// The document is the file it has as its standard input.
#[cfg(desktop)]
pub fn run_worker_if_requested() -> Option<i32> {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new(WORKER)) {
        return None;
    }
    Some(if worker().is_ok() { 0 } else { 1 })
}

#[cfg(desktop)]
fn worker() -> Result<(), Box<dyn std::error::Error>> {
    use pdfium_render::prelude::*;
    use std::io::Write;
    #[cfg(unix)]
    close_inherited_descriptors()?;
    // Resource limits affect this child only. The parent's wall-clock deadline
    // additionally covers native code that stalls without consuming CPU time.
    #[cfg(unix)]
    unsafe {
        let cpu = libc::rlimit {
            rlim_cur: 15,
            rlim_max: 15,
        };
        let core = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0
            || libc::setrlimit(libc::RLIMIT_CORE, &core) != 0
        {
            return Err("Could not constrain PDF renderer".into());
        }
        #[cfg(linux_desktop)]
        {
            let memory = libc::rlimit {
                rlim_cur: 768 * 1024 * 1024,
                rlim_max: 768 * 1024 * 1024,
            };
            if libc::setrlimit(libc::RLIMIT_AS, &memory) != 0 {
                return Err("Could not limit PDF memory".into());
            }
            libc::setpriority(libc::PRIO_PROCESS, 0, 10);
        }
    }
    let index: u32 = std::env::args().nth(2).ok_or("Missing PDF page")?.parse()?;
    // Closed once it is read, so nothing in the document can reach the file.
    let data = read_document(standard_input())?;
    let executable = std::env::current_exe()?;
    let library = library_path(&executable)?;
    let pdfium = Pdfium::new(Pdfium::bind_to_library(library)?);
    #[cfg(any(linux_desktop, target_os = "macos"))]
    sandbox()?;
    let document = pdfium.load_pdf_from_byte_slice(&data, None)?;
    let count = u32::try_from(document.pages().len())?;
    if index >= count {
        return Err("PDF page out of range".into());
    }
    let page = document.pages().get(index.try_into()?)?;
    let (width, height) = pixels(page.width().value, page.height().value, MAX_EDGE)?;
    let mut drawn = vec![0; width as usize * height as usize * 4];
    let mut bitmap = PdfBitmap::from_bytes(
        width as i32,
        height as i32,
        PdfBitmapFormat::BGRA,
        &mut drawn,
    )?;
    // It draws red first, as the app takes it.
    page.render_into_bitmap_with_config(
        &mut bitmap,
        &PdfRenderConfig::new().set_fixed_size(width as i32, height as i32),
    )?;
    drop(bitmap);
    let mut output = std::io::stdout().lock();
    output.write_all(MAGIC)?;
    for value in [count, width, height] {
        output.write_all(&value.to_le_bytes())?;
    }
    // Row by row, without the byte for transparency.
    let mut line = vec![0; width as usize * 3];
    for row in drawn.chunks_exact(width as usize * 4) {
        let row = row.as_chunks::<4>().0;
        for (to, from) in line.as_chunks_mut::<3>().0.iter_mut().zip(row) {
            to.copy_from_slice(&from[..3]);
        }
        output.write_all(&line)?;
    }
    output.flush()?;
    Ok(())
}

/// The worker's standard input as a file, which closes it when dropped.
#[cfg(desktop)]
fn standard_input() -> std::fs::File {
    // SAFETY: nothing else in the worker reads or closes its standard input.
    #[cfg(unix)]
    unsafe {
        use std::os::fd::FromRawFd;
        std::fs::File::from_raw_fd(libc::STDIN_FILENO)
    }
    #[cfg(windows)]
    unsafe {
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        std::fs::File::from_raw_handle(std::io::stdin().as_raw_handle())
    }
}

/// Closes every file descriptor above stderr that the worker inherited. The
/// sandbox still lets it read and write descriptors it holds, so a socket or
/// file the app opened without close-on-exec would stay within its reach.
/// The worker needs only the document as its stdin, stdout and stderr.
#[cfg(all(unix, desktop))]
fn close_inherited_descriptors() -> std::io::Result<()> {
    #[cfg(linux_desktop)]
    {
        // close_range(2), from Linux 5.9 on, closes them in one call.
        if unsafe { libc::syscall(libc::SYS_close_range, 3, libc::c_uint::MAX, 0) } == 0 {
            return Ok(());
        }
    }
    let listing = if cfg!(linux_desktop) {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    let open: Vec<libc::c_int> = std::fs::read_dir(listing)?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|&descriptor| descriptor > 2)
        .collect();
    for descriptor in open {
        // The listing's own descriptor is among them, already closed.
        unsafe { libc::close(descriptor) };
    }
    Ok(())
}

// The document has been read by now. Landlock leaves only the system font
// directories readable. Kernels without Landlock, such as Raspberry Pi OS's,
// can't limit file access to those directories, so there seccomp blocks
// opening any file and PDFs that rely on installed fonts render with PDFium's
// built-in ones. Seccomp also denies networking, process creation, ptrace and
// signal delivery.
#[cfg(linux_desktop)]
fn sandbox() -> Result<(), Box<dyn std::error::Error>> {
    use landlock::{
        ABI, Access, AccessFs, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus,
        path_beneath_rules,
    };
    use seccompiler::{BpfProgram, SeccompAction, SeccompFilter};
    let status = Ruleset::default()
        .handle_access(AccessFs::from_all(ABI::V1))?
        .create()?
        .add_rules(path_beneath_rules(
            [
                "/usr/share/fonts",
                "/usr/local/share/fonts",
                "/etc/fonts",
                "/var/cache/fontconfig",
            ],
            AccessFs::from_read(ABI::V1),
        ))?
        .restrict_self()?;
    if !status.no_new_privs {
        return Err("PDF sandbox requires no_new_privs".into());
    }
    let read_fonts = match status.ruleset {
        RulesetStatus::FullyEnforced => true,
        RulesetStatus::NotEnforced => false,
        // Part of the file access would remain unrestricted.
        RulesetStatus::PartiallyEnforced => {
            return Err("PDF sandbox requires full Linux Landlock support".into());
        }
    };
    let mut calls = vec![
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_close,
        libc::SYS_readv,
        libc::SYS_writev,
        libc::SYS_pread64,
        libc::SYS_lseek,
        libc::SYS_fstat,
        // glibc implements fstat() with newfstatat on an empty path.
        libc::SYS_newfstatat,
        libc::SYS_fcntl,
        libc::SYS_flock,
        libc::SYS_brk,
        libc::SYS_mmap,
        libc::SYS_mprotect,
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_madvise,
        libc::SYS_futex,
        libc::SYS_clock_gettime,
        libc::SYS_gettimeofday,
        libc::SYS_getpid,
        libc::SYS_gettid,
        libc::SYS_getuid,
        libc::SYS_geteuid,
        libc::SYS_getgid,
        libc::SYS_getegid,
        libc::SYS_rt_sigreturn,
        libc::SYS_rt_sigprocmask,
        libc::SYS_rt_sigaction,
        libc::SYS_sigaltstack,
        libc::SYS_getrandom,
        libc::SYS_sched_yield,
        libc::SYS_exit,
        libc::SYS_exit_group,
    ];
    if read_fonts {
        calls.extend([
            libc::SYS_openat,
            libc::SYS_statx,
            libc::SYS_faccessat,
            libc::SYS_faccessat2,
            libc::SYS_getdents64,
            libc::SYS_readlinkat,
        ]);
        #[cfg(target_arch = "x86_64")]
        calls.extend([
            libc::SYS_open,
            libc::SYS_access,
            libc::SYS_stat,
            libc::SYS_lstat,
            libc::SYS_readlink,
        ]);
    }
    let filter: BpfProgram = SeccompFilter::new(
        calls.into_iter().map(|number| (number, vec![])).collect(),
        SeccompAction::Errno(libc::EPERM as u32),
        SeccompAction::Allow,
        std::env::consts::ARCH.try_into()?,
    )?
    .try_into()?;
    seccompiler::apply_filter(&filter)?;
    Ok(())
}

// PDFium is loaded and the document read, so the worker only needs memory
// and the output pipe it already holds. Deny every operation mediated by the
// sandbox, including opening files and network connections. PDFs that need
// installed fonts use PDFium's built-in fonts instead. If the sandbox fails
// to initialize, the worker stops before parsing anything.
#[cfg(target_os = "macos")]
fn sandbox() -> std::io::Result<()> {
    flectar_macos_sandbox::deny_all()
}

#[cfg(desktop)]
fn library_path(executable: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let directory = executable.parent().ok_or("Missing application directory")?;
    let name = pdfium_render::prelude::Pdfium::pdfium_platform_library_name();
    #[cfg(linux_desktop)]
    {
        // Linux packages keep private libraries out of the executable directory.
        for libdir in ["../lib64/flectar-mail", "../lib/flectar-mail"] {
            let packaged = directory.join(libdir).join(&name);
            if packaged.is_file() {
                return Ok(packaged);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let packaged = directory.join("../Frameworks").join(&name);
        if packaged.is_file() {
            return Ok(packaged);
        }
    }
    Ok(directory.join(name))
}

/// Stands in for PDFium, which tests of the app don't have. The checks before
/// it stay in place.
#[cfg(test)]
pub(crate) mod stand_in {
    use super::Page;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    type Drawing = std::pin::Pin<Box<dyn Future<Output = Result<Page, String>> + Send>>;
    type Draw = Arc<dyn Fn(u32) -> Drawing + Send + Sync>;
    static DRAW: Mutex<Option<Draw>> = Mutex::new(None);
    static TURN: Mutex<()> = Mutex::new(());

    /// Tests with a stand-in take turns, each while it holds this.
    pub(crate) struct StandIn(#[allow(dead_code)] MutexGuard<'static, ()>);
    impl StandIn {
        pub(crate) fn new(draw: impl Fn(u32) -> Drawing + Send + Sync + 'static) -> Self {
            let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
            *DRAW.lock().unwrap() = Some(Arc::new(draw));
            Self(turn)
        }
    }
    impl Drop for StandIn {
        fn drop(&mut self) {
            *DRAW.lock().unwrap() = None;
        }
    }
    pub(super) fn draw(index: u32) -> Option<Drawing> {
        let draw = DRAW.lock().unwrap().clone()?;
        Some(draw(index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_unbounded_renderer_dimensions() {
        assert!(within_limits(0, 10).is_err());
        assert!(within_limits(u32::MAX, u32::MAX).is_err());
        assert!(within_limits(MAX_EDGE + 1, 1).is_err());
        assert!(within_limits(MAX_EDGE, 1).is_ok());
    }

    #[test]
    fn a_page_of_any_shape_stays_within_the_pixel_limit() {
        assert_eq!(pixels(595.0, 842.0, MAX_EDGE), Ok((2035, 2880)));
        assert_eq!(pixels(842.0, 595.0, MAX_EDGE), Ok((2880, 2035)));
        assert_eq!(pixels(200.0, 200.0, 2048), Ok((2048, 2048)));
        for (width, height) in [(f32::MAX, 1.0), (1.0, f32::MAX), (f32::MIN_POSITIVE, 1.0)] {
            let (width, height) = pixels(width, height, 2048).unwrap();
            assert!((1..=2048).contains(&width) && (1..=2048).contains(&height));
        }
        for invalid in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert!(pixels(invalid, 1.0, 2048).is_err());
            assert!(pixels(1.0, invalid, 2048).is_err());
        }
    }

    /// The limit counts from the open file, so one that has grown past it since
    /// its size was listed never reaches PDFium.
    #[tokio::test]
    async fn only_a_file_that_is_a_pdf_within_the_limit_passes() {
        use std::io::{Seek, Write};
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"%PDF-1.7 and more").unwrap();
        file.rewind().unwrap();
        let mut opened = tokio::fs::File::from_std(file.try_clone().unwrap());
        check(&mut opened).await.unwrap();
        // It is read from its start.
        let data = read_document(file.try_clone().unwrap()).unwrap();
        assert_eq!(data, b"%PDF-1.7 and more");

        file.set_len(MAX_DOCUMENT_BYTES as u64).unwrap();
        file.rewind().unwrap();
        check(&mut opened).await.unwrap();
        // It grows after the check.
        file.set_len(MAX_DOCUMENT_BYTES as u64 + 1).unwrap();
        assert_eq!(
            read_document(file.try_clone().unwrap()).unwrap_err(),
            TOO_LARGE
        );
        file.rewind().unwrap();
        assert_eq!(check(&mut opened).await.unwrap_err(), TOO_LARGE);

        for content in ["<html>", "%PD", ""] {
            file.set_len(0).unwrap();
            file.rewind().unwrap();
            file.write_all(content.as_bytes()).unwrap();
            file.rewind().unwrap();
            let refused = "This file does not look like a PDF. Download it to view locally.";
            assert_eq!(check(&mut opened).await.unwrap_err(), refused);
            assert_eq!(
                read_document(file.try_clone().unwrap()).unwrap_err(),
                refused
            );
        }
    }
}
