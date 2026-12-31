//! The system's print window (PrintJob.java), which shows and prints the PDF the app writes.
use flectar_mail::print_job::{Failed, Opening, Paper, PrintHost, PrintJob, Unwritten};
use jni::{
    JNIEnv, JavaVM,
    objects::{JClass, JObject, JString, JValue},
    sys::{jfloat, jint, jlong},
};
use std::{
    cell::RefCell,
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

/// Android's own browser prints them (chromium, android_webview/browser/aw_pdf_exporter.cc).
const BACKGROUNDS: bool = true;

/// What `nativeWrite` answers in place of a number of pages.
const CANCELLED: jint = -1;
const FAILED: jint = -2;

/// The job in the print window, with a number of its own. There is one window at a time.
static JOB: Mutex<(jlong, Option<Arc<PrintJob>>)> = Mutex::new((0, None));

/// The app's newest window. The process outlives it, and may open another.
static APP: Mutex<Option<slint::android::AndroidApp>> = Mutex::new(None);

/// Until the window asks for its first pages.
static OPENING: Opening = Opening::new();

struct PrintWindow;

pub fn install(app: &slint::android::AndroidApp) {
    *APP.lock().unwrap_or_else(PoisonError::into_inner) = Some(app.clone());
    flectar_mail::print_job::install(Arc::new(PrintWindow));
}

impl PrintHost for PrintWindow {
    fn print(&self, job: PrintJob, _failed: Failed) -> Result<(), String> {
        if !OPENING.begin(Instant::now()) {
            return Ok(());
        }
        open(job).inspect_err(|_| OPENING.end())
    }
}

fn open(job: PrintJob) -> Result<(), String> {
    let app = APP.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(app) = &*app else {
        return Err("the app has no window".into());
    };
    let title = job.title().to_owned();
    let id = {
        let mut current = JOB.lock().unwrap_or_else(PoisonError::into_inner);
        *current = (current.0 + 1, Some(Arc::new(job)));
        current.0
    };
    // SAFETY: AndroidApp owns these live VM and Activity references.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }.map_err(|e| e.to_string())?;
    let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let shown = (|| {
        let class = crate::java::app_class(&mut env, &activity, "com.flectar.mail.PrintJob")?;
        let title = env.new_string(title)?;
        env.call_static_method(
            class,
            "show",
            "(Landroid/app/Activity;JLjava/lang/String;)V",
            &[
                JValue::Object(&activity),
                JValue::Long(id),
                JValue::Object(&title),
            ],
        )?;
        Ok(())
    })();
    shown.map_err(|error: jni::errors::Error| {
        let _ = env.exception_clear();
        error.to_string()
    })
}

/// Writes job `id` as a PDF to `path`, and answers with its number of pages. The sizes are in
/// points. `signal` is the print window's CancellationSignal.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_flectar_mail_PrintJob_nativeWrite(
    mut env: JNIEnv,
    _class: JClass,
    id: jlong,
    path: JString,
    width: jfloat,
    height: jfloat,
    left: jfloat,
    top: jfloat,
    right: jfloat,
    bottom: jfloat,
    signal: JObject,
) -> jint {
    OPENING.end();
    let job = {
        let current = JOB.lock().unwrap_or_else(PoisonError::into_inner);
        current.1.clone().filter(|_| current.0 == id)
    };
    let path = env.get_string(&path).map(String::from);
    let (Some(job), Ok(path)) = (job, path) else {
        return CANCELLED;
    };
    let paper = Paper {
        width,
        height,
        left,
        top,
        right,
        bottom,
    };
    let env = RefCell::new(env);
    let cancelled = || {
        env.borrow_mut()
            .call_method(&signal, "isCanceled", "()Z", &[])
            .and_then(|answer| answer.z())
            .unwrap_or(true)
    };
    let written = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        job.write(paper, BACKGROUNDS, cancelled)
    }));
    let error = match written {
        Ok(Ok((pdf, pages))) => match std::fs::write(path, pdf) {
            Ok(()) => return jint::try_from(pages).unwrap_or(FAILED),
            Err(error) => error.to_string(),
        },
        Ok(Err(Unwritten::Cancelled)) => return CANCELLED,
        Ok(Err(Unwritten::Failed(error))) => error,
        Err(_) => "the PDF writer ended with an error".into(),
    };
    tracing::warn!(%error, "a message could not be printed");
    FAILED
}

/// The print window is closed, and job `id` with it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_flectar_mail_PrintJob_nativeFinished(
    _env: JNIEnv,
    _class: JClass,
    id: jlong,
) {
    let mut current = JOB.lock().unwrap_or_else(PoisonError::into_inner);
    if current.0 == id {
        OPENING.end();
        current.1 = None;
    }
}
