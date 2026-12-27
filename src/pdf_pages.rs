//! The open page of a PDF, for the previews in Mail and in Files. It is drawn
//! with the pixels it is shown with, and quietly once more when the zoom, the
//! window or its screen has given it others.
use crate::PageView;
use crate::pdf_preview::{self, Page, Room, Shown, Size, Zoom};
use flectar_mail_core::tasks::SpawnTask as _;
use std::{
    io::ErrorKind,
    path::PathBuf,
    pin::Pin,
    rc::Rc,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// How long the zoom and the window have to rest before a page is drawn again.
const REST: Duration = Duration::from_millis(150);

type Fetching = Pin<Box<dyn Future<Output = Result<PathBuf, String>> + Send>>;

/// Where a PDF is on this computer, and how to get it again if it has gone.
#[derive(Clone)]
pub(crate) struct Source {
    path: PathBuf,
    again: Arc<dyn Fn() -> Fetching + Send + Sync>,
}
impl Source {
    pub(crate) fn new(path: PathBuf, again: impl Fn() -> Fetching + Send + Sync + 'static) -> Self {
        Self {
            path,
            again: Arc::new(again),
        }
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Draws page `index` from the file as it is now.
    pub(crate) async fn draw(&self, index: u32, shown: Shown) -> Result<Page, String> {
        let file = match tokio::fs::File::open(&self.path).await {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                tokio::fs::File::open((self.again)().await?).await
            }
            opened => opened,
        }
        .map_err(|error| error.to_string())?;
        pdf_preview::render(file, index, shown).await
    }
}

struct Drawn {
    source: Source,
    index: u32,
    size: Size,
    pixels: (u32, u32),
}

#[derive(Default)]
struct State {
    drawn: Option<Drawn>,
    /// How the preview shows the page, once there is one.
    view: Option<Zoom>,
    /// Another page is on its way, so this one isn't drawn again.
    turning: bool,
    redraw: Option<tokio::task::AbortHandle>,
    /// Counts what makes a drawing under way worthless.
    changes: u64,
}
impl State {
    fn stop(&mut self) {
        self.changes += 1;
        if let Some(redraw) = self.redraw.take() {
            redraw.abort();
        }
    }
}
impl Drop for State {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The page a preview shows, for its controller on any thread.
#[derive(Clone, Default)]
pub(crate) struct OpenPage(Arc<Mutex<State>>);

impl OpenPage {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The preview shows something else or nothing.
    pub(crate) fn close(&self) {
        let mut state = self.state();
        state.stop();
        (state.drawn, state.view, state.turning) = (None, None, false);
    }

    /// The PDF whose page is open.
    pub(crate) fn source(&self) -> Option<Source> {
        Some(self.state().drawn.as_ref()?.source.clone())
    }

    /// How the next page will be shown: as the one before it, or as wide as the
    /// `room` for the first.
    pub(crate) fn next_shown(&self, room: Room, scale: f32) -> Shown {
        Shown {
            zoom: self.state().view.unwrap_or(Zoom::Fitting(room)),
            scale,
        }
    }

    /// Another page has been asked for, which ends a drawing under way.
    pub(crate) fn turn(&self) {
        let mut state = self.state();
        state.stop();
        state.turning = true;
    }

    /// The page asked for didn't come, so the one before stays.
    pub(crate) fn stay(&self) {
        self.state().turning = false;
    }

    /// `page` is shown now.
    pub(crate) fn show(&self, source: Source, page: &Page) {
        let mut state = self.state();
        state.stop();
        state.turning = false;
        state.drawn = Some(Drawn {
            source,
            index: page.index,
            size: page.size,
            pixels: (page.pixels.width(), page.pixels.height()),
        });
    }
}

/// Draws the open page again for the size it is shown at, on the UI thread.
/// Nobody hears of it: until it has come, and if it fails, the page stays as it
/// was drawn.
#[derive(Clone)]
pub(crate) struct Redraw(Rc<Inner>);

struct Inner {
    page: OpenPage,
    runtime: tokio::runtime::Handle,
    /// The zoom the page is shown at, fitted or not.
    zoom: std::cell::Cell<f32>,
    /// Runs while the zoom and the window may still be changing.
    rest: slint::Timer,
    /// The window's pixels to a point, while there is a window.
    scale: Box<dyn Fn() -> Option<f32>>,
    show: Box<dyn Fn(slint::Image)>,
}

impl Redraw {
    pub(crate) fn new(
        page: OpenPage,
        runtime: tokio::runtime::Handle,
        scale: impl Fn() -> Option<f32> + 'static,
        show: impl Fn(slint::Image) + 'static,
    ) -> Self {
        Self(Rc::new(Inner {
            page,
            runtime,
            zoom: std::cell::Cell::new(1.0),
            rest: slint::Timer::default(),
            scale: Box::new(scale),
            show: Box::new(show),
        }))
    }

    /// The preview shows its page in another way than before.
    pub(crate) fn viewed(&self, view: PageView) {
        self.0.zoom.set(view.zoom);
        let turning = {
            let mut state = self.0.page.state();
            state.view = Some(if view.fitting {
                Zoom::Fitting(view.room.into())
            } else {
                Zoom::Set(view.zoom)
            });
            state.turning
        };
        if turning || self.due().is_some() {
            self.wait();
        } else {
            // It is shown as it was drawn again, so a drawing for the size in
            // between is no longer wanted either.
            self.0.rest.stop();
            self.0.page.state().stop();
        }
    }

    fn wait(&self) {
        let weak = Rc::downgrade(&self.0);
        self.0
            .rest
            .start(slint::TimerMode::SingleShot, REST, move || {
                if let Some(inner) = weak.upgrade() {
                    Self(inner).draw();
                }
            });
    }

    /// How the page is shown, if it wasn't drawn for that. A pixel more or less
    /// comes from rounding, and the preview copies such a page as it is.
    fn due(&self) -> Option<Shown> {
        let shown = Shown {
            zoom: Zoom::Set(self.0.zoom.get()),
            scale: (self.0.scale)()?,
        };
        let state = self.0.page.state();
        let drawn = state.drawn.as_ref()?;
        let (width, height) = drawn.size.pixels(shown);
        let other = width.abs_diff(drawn.pixels.0) > 1 || height.abs_diff(drawn.pixels.1) > 1;
        other.then_some(shown)
    }

    fn draw(&self) {
        if self.0.page.state().turning {
            // The next page is drawn as this one was shown when it was asked
            // for, which can have changed since. Until it has come, only the
            // page before it could be looked at.
            return self.wait();
        }
        let Some(shown) = self.due() else {
            return;
        };
        let mut state = self.0.page.state();
        let Some((source, index)) = state
            .drawn
            .as_ref()
            .map(|drawn| (drawn.source.clone(), drawn.index))
        else {
            return;
        };
        state.stop();
        let changes = state.changes;
        let drawing = self
            .0
            .runtime
            .spawn_task(async move { source.draw(index, shown).await });
        state.redraw = Some(drawing.abort_handle());
        drop(state);
        let weak = Rc::downgrade(&self.0);
        let shows = slint::spawn_local(async move {
            let Ok(Ok(page)) = drawing.await else {
                return;
            };
            let Some(inner) = weak.upgrade() else {
                return;
            };
            {
                let mut state = inner.page.state();
                if state.changes != changes {
                    return;
                }
                let Some(drawn) = state.drawn.as_mut() else {
                    return;
                };
                drawn.pixels = (page.pixels.width(), page.pixels.height());
            }
            (inner.show)(page.image());
        });
        if shows.is_err() {
            self.0.page.state().stop();
        }
    }
}
