//! The signed-in account's presentation, separate from its login identity.
use super::*;
#[cfg(not(test))]
use seeddesk_core::user_profile::Observer;
use seeddesk_core::user_profile::{Error, Snapshot};
use seeddesk_ui::appearance::Image;

const MAX_PICTURE_EDGE: u32 = 256;
const MAX_PICTURE_SIZES: usize = 4;

#[derive(Default)]
struct AccountPresentation {
    name: String,
    thumbnail: Option<Arc<Image>>,
    pictures: Vec<(u32, Arc<RasterImage>)>,
}

impl AccountPresentation {
    fn accept(&mut self, uid: u32, reply: std::result::Result<Snapshot, Error>) -> bool {
        let (name, thumbnail) = match reply {
            Ok(snapshot) if snapshot.profile.uid == uid => {
                let name = snapshot
                    .profile
                    .real_name
                    .chars()
                    .filter(|character| !character.is_control())
                    .take(256)
                    .collect::<String>()
                    .trim()
                    .to_owned();
                let thumbnail = snapshot.thumbnail.filter(|image| {
                    image.width <= MAX_PICTURE_EDGE
                        && image.height <= MAX_PICTURE_EDGE
                        && image.validate().is_ok()
                });
                (name, thumbnail)
            }
            _ => (String::new(), None),
        };
        let changed = self.name != name || self.thumbnail != thumbnail;
        if self.thumbnail != thumbnail {
            self.pictures.clear();
        }
        self.name = name;
        self.thumbnail = thumbnail;
        changed
    }

    fn display_name<'a>(&'a self, login: &'a str) -> &'a str {
        if self.name.is_empty() {
            login
        } else {
            &self.name
        }
    }

    fn picture(&mut self, edge: u32) -> Option<Arc<RasterImage>> {
        if edge == 0 || edge > MAX_PICTURE_EDGE {
            return None;
        }
        if let Some((_, picture)) = self.pictures.iter().find(|(size, _)| *size == edge) {
            return Some(Arc::clone(picture));
        }
        let image = self.thumbnail.as_ref()?;
        let fitted = seeddesk_core::icon::Bitmap {
            width: image.width,
            height: image.height,
            pixels: image.pixels.as_chunks::<4>().0.to_vec(),
        }
        .fitted(edge);
        let pixels = fitted
            .pixels
            .into_iter()
            .flat_map(|pixel| premultiplied_rgba(pixel, pixel[3]))
            .collect::<Vec<_>>();
        let picture = Arc::new(RasterImage {
            id: raster_image_identity(edge, edge, &pixels),
            width: edge,
            height: edge,
            pixels: pixels.into(),
        });
        if self.pictures.len() == MAX_PICTURE_SIZES {
            self.pictures.remove(0);
        }
        self.pictures.push((edge, Arc::clone(&picture)));
        Some(picture)
    }
}

#[derive(Default)]
struct AccountCache {
    presentation: AccountPresentation,
    #[cfg(not(test))]
    observer: Option<Observer>,
    #[cfg(not(test))]
    started: bool,
}

thread_local! {
    static ACCOUNT_PROFILE: RefCell<AccountCache> = RefCell::new(AccountCache::default());
}

/// Starts once per active generation. Tests supply snapshots without a host bus.
pub(super) fn start_account_profile() {
    #[cfg(not(test))]
    ACCOUNT_PROFILE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if !cache.started {
            cache.started = true;
            cache.observer = Observer::start().ok();
        }
    });
}

/// Drains completed events on existing desktop requests; never queries a bus.
pub(super) fn poll_account_profile() {
    #[cfg(not(test))]
    ACCOUNT_PROFILE.with(|cache| {
        let mut cache = cache.borrow_mut();
        for _ in 0..8 {
            let Some(observer) = cache.observer.as_ref() else {
                break;
            };
            let uid = observer.uid();
            let reply = match observer.try_recv() {
                Ok(reply) => reply,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    cache.observer = None;
                    Err(Error::Unavailable)
                }
            };
            cache.presentation.accept(uid, reply);
        }
    });
}

/// The Unix username remains the fallback and the authentication identity.
pub(super) fn account_display_name() -> String {
    ACCOUNT_PROFILE.with(|cache| {
        cache
            .borrow()
            .presentation
            .display_name(session_user())
            .to_owned()
    })
}

/// Fits cached pixels once per size. No decoding, filesystem or system calls.
pub(super) fn account_profile_picture(edge: u32) -> Option<Arc<RasterImage>> {
    ACCOUNT_PROFILE.with(|cache| cache.borrow_mut().presentation.picture(edge))
}

#[cfg(test)]
#[path = "user_profile_tests.rs"]
mod tests;
