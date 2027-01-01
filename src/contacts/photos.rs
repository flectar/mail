//! The photos of the contacts on screen. A list keeps one small picture for
//! each, made at the size the rows draw. The form's larger one is only made
//! for the contact that is open, and the row's stands in for it until then.

use super::ContactDirectoryState;
use crate::{
    AppWindow,
    favicon::{self, FaviconImage, physical_pixel_side},
    mail::CoreMailSource,
};
use slint::{ComponentHandle, Rgba8Pixel, SharedPixelBuffer};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

/// The sides of the two avatars in ui/views/contacts-view.slint.
const ROW_SIDE: f32 = 38.0;
const FORM_SIDE: f32 = 52.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PhotoPlace {
    Rows,
    Form,
}

/// Photos to be made into pictures of `side` pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PhotoRequest {
    pub(crate) place: PhotoPlace,
    ticket: u64,
    pub(crate) hashes: Vec<String>,
    pub(crate) side: u32,
}

/// The pictures for a request. One that couldn't be made is missing.
pub(crate) struct PhotoUpdate {
    pub(crate) request: PhotoRequest,
    pub(crate) pictures: HashMap<String, FaviconImage>,
}

/// Makes pictures in the background and hands them to [`photos_arrived`].
pub(crate) type PhotoMaker = Rc<dyn Fn(PhotoRequest)>;

struct FormPhoto {
    hash: String,
    side: u32,
    ticket: u64,
    picture: Option<slint::Image>,
}

#[derive(Default)]
pub(crate) struct ContactPhotos {
    /// The rows' pictures, by the hash of the photo.
    rows: HashMap<String, slint::Image>,
    /// The side the rows' pictures are made at. None while avatars are off.
    side: Option<u32>,
    form: Option<FormPhoto>,
    /// The last request for all rows. A new list outdates it.
    rows_ticket: u64,
    tickets: u64,
    pub(crate) maker: Option<PhotoMaker>,
}

impl ContactPhotos {
    pub(super) fn row(&self, hash: Option<&String>) -> Option<&slint::Image> {
        self.rows.get(hash?)
    }

    /// Lets go of every picture. What is still being made comes too late.
    pub(crate) fn clear(&mut self) {
        self.rows = HashMap::new();
        self.form = None;
        self.rows_ticket = self.ticket();
    }

    fn ticket(&mut self) -> u64 {
        self.tickets += 1;
        self.tickets
    }

    /// Takes the pictures that came with a page of contacts.
    pub(crate) fn take_page(
        &mut self,
        first: bool,
        side: Option<u32>,
        pictures: HashMap<String, FaviconImage>,
    ) {
        if first {
            self.rows.clear();
            self.rows_ticket = self.ticket();
        }
        self.side = side;
        self.insert(pictures);
    }

    fn insert(&mut self, pictures: HashMap<String, FaviconImage>) {
        self.rows.extend(
            pictures
                .into_iter()
                .map(|(hash, picture)| (hash, image(&picture))),
        );
    }

    fn request(&self, request: PhotoRequest) {
        if let Some(maker) = &self.maker {
            maker(request);
        }
    }
}

/// The mail view keeps the last pictures it made this way. These go with the
/// view, so they aren't made there.
fn image(picture: &FaviconImage) -> slint::Image {
    slint::Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &picture.pixels,
        picture.width,
        picture.height,
    ))
}

fn side(app: &AppWindow, side: f32) -> Option<u32> {
    app.get_show_avatars()
        .then(|| physical_pixel_side(side, app.window().scale_factor()))
}

/// The side of the rows' pictures on this screen. None while avatars are off.
pub(crate) fn row_side(app: &AppWindow) -> Option<u32> {
    side(app, ROW_SIDE)
}

/// Reads these photos and makes a picture of each.
pub(crate) async fn make_photos(
    core: &CoreMailSource,
    hashes: impl IntoIterator<Item = String>,
    side: u32,
) -> HashMap<String, FaviconImage> {
    let mut pictures = HashMap::new();
    for hash in hashes {
        if !pictures.contains_key(&hash)
            && let Ok(Some(bytes)) = core.contact_photo(hash.clone()).await
            && let Ok(picture) = favicon::decode_profile_avatar(bytes, side).await
        {
            pictures.insert(hash, picture);
        }
    }
    pictures
}

/// Shows the photo of the contact in the form, or none.
pub(super) fn show_form_photo(app: &AppWindow, photos: &mut ContactPhotos, hash: Option<&String>) {
    let (Some(hash), Some(side)) = (hash, side(app, FORM_SIDE)) else {
        photos.form = None;
        app.set_contact_has_photo(false);
        app.set_contact_photo(slint::Image::default());
        return;
    };
    let shown = photos.form.take().filter(|form| form.hash == *hash);
    let form = match shown {
        Some(form) if form.side == side => form,
        // The picture for another screen stays until the new one is there.
        other => {
            let ticket = photos.ticket();
            photos.request(PhotoRequest {
                place: PhotoPlace::Form,
                ticket,
                hashes: vec![hash.clone()],
                side,
            });
            FormPhoto {
                hash: hash.clone(),
                side,
                ticket,
                picture: other.and_then(|form| form.picture),
            }
        }
    };
    let picture = form.picture.as_ref().or_else(|| photos.row(Some(hash)));
    app.set_contact_has_photo(picture.is_some());
    app.set_contact_photo(picture.cloned().unwrap_or_default());
    photos.form = Some(form);
}

/// Avatars were switched on or off, or the window came to a screen with
/// another scale: makes the pictures of the contacts on screen anew. The old
/// ones stay until the new ones are there.
pub(crate) fn refresh_photos(app: &AppWindow, state: &Rc<RefCell<ContactDirectoryState>>) {
    let rows_changed = {
        let mut directory = state.borrow_mut();
        let directory = &mut *directory;
        let photos = &mut directory.photos;
        let side = row_side(app);
        let changed = photos.side != side;
        if changed {
            photos.side = side;
            photos.rows_ticket = photos.ticket();
            let mut hashes = directory
                .contacts
                .iter()
                .filter_map(|contact| contact.details.photo_hash.clone())
                .collect::<Vec<_>>();
            hashes.sort_unstable();
            hashes.dedup();
            match side {
                Some(side) if !hashes.is_empty() => photos.request(PhotoRequest {
                    place: PhotoPlace::Rows,
                    ticket: photos.rows_ticket,
                    hashes,
                    side,
                }),
                Some(_) => {}
                None => photos.rows = HashMap::new(),
            }
        }
        let opened = directory
            .opened
            .as_ref()
            .and_then(|contact| contact.details.photo_hash.as_ref());
        show_form_photo(app, photos, opened);
        changed && side.is_none()
    };
    if rows_changed {
        super::apply_contact_rows(app, state);
    }
}

/// Shows pictures that were made in the background, unless something else
/// was asked for since.
pub(crate) fn photos_arrived(
    app: &AppWindow,
    state: &Rc<RefCell<ContactDirectoryState>>,
    update: PhotoUpdate,
) {
    let mut directory = state.borrow_mut();
    let photos = &mut directory.photos;
    match update.request.place {
        PhotoPlace::Form => {
            let Some(form) = photos
                .form
                .as_mut()
                .filter(|form| form.ticket == update.request.ticket)
            else {
                return;
            };
            if let Some(picture) = update.pictures.get(&form.hash) {
                let picture = image(picture);
                form.picture = Some(picture.clone());
                app.set_contact_photo(picture);
                app.set_contact_has_photo(true);
            }
        }
        PhotoPlace::Rows => {
            if photos.rows_ticket != update.request.ticket {
                return;
            }
            photos.insert(update.pictures);
            drop(directory);
            super::apply_contact_rows(app, state);
        }
    }
}
