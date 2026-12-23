//! The previews a window keeps: pictures within a budget of bytes and
//! everything else within a count, the one longest out of sight dropped first
//! and never one that is on screen.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use super::Preview;
use crate::app::{Stamp, Stamped};
use crate::canvas::Canvas;
use crate::picture::Picture;

/// What the kept pictures hold together: several screens of tiles.
pub(crate) const PICTURE_BYTES: usize = 48 * 1024 * 1024;
/// How many answers that are no picture are kept. The longest is a few lines
/// of text, so they are counted rather than weighed, and a folder of text
/// files never costs a picture its place.
pub(crate) const OTHERS: usize = 1024;

struct Kept {
    preview: Preview,
    /// Whether this is everything there is to show of the file, or only that
    /// a row's small mark has no picture.
    settled: bool,
    used: u64,
}

pub(crate) struct Cache {
    kept: HashMap<Stamp, Kept>,
    picture_budget: usize,
    other_budget: usize,
    picture_bytes: usize,
    /// Counts every use, so the smallest is the one longest unused.
    clock: u64,
    /// Where the newest look at the screen began: what was used since then is
    /// being shown.
    shown_since: u64,
}

impl Default for Cache {
    fn default() -> Self {
        Self::within(PICTURE_BYTES, OTHERS)
    }
}

fn bytes_of(preview: &Preview) -> Option<usize> {
    match preview {
        Preview::Picture(picture) => Some(std::mem::size_of_val(picture.pixels())),
        _ => None,
    }
}

impl Cache {
    pub(crate) fn within(picture_budget: usize, other_budget: usize) -> Self {
        Self {
            kept: HashMap::new(),
            picture_budget,
            other_budget,
            picture_bytes: 0,
            clock: 0,
            shown_since: 0,
        }
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// The rows on screen are about to be named with [`Self::show`].
    pub(crate) fn look_again(&mut self) {
        self.shown_since = self.tick();
    }

    /// The file is on screen. Whether what is kept answers for it: for a
    /// mark anything does, for a tile only a settled preview.
    pub(crate) fn show(&mut self, file: &dyn Stamped, tile: bool) -> bool {
        let used = self.tick();
        self.kept.get_mut(file).is_some_and(|kept| {
            kept.used = used;
            kept.settled || !tile
        })
    }

    pub(crate) fn get(&self, file: &dyn Stamped) -> Option<&Preview> {
        self.kept
            .get(file)
            .filter(|kept| kept.settled)
            .map(|kept| &kept.preview)
    }

    pub(crate) fn insert(&mut self, stamp: Stamp, preview: Preview, settled: bool) {
        let used = self.tick();
        self.picture_bytes += bytes_of(&preview).unwrap_or(0);
        let replaced = self.kept.insert(
            stamp,
            Kept {
                preview,
                settled,
                used,
            },
        );
        self.picture_bytes -= replaced
            .and_then(|kept| bytes_of(&kept.preview))
            .unwrap_or(0);
        while self.picture_bytes > self.picture_budget && self.drop_one(true) {}
        while self.others() > self.other_budget && self.drop_one(false) {}
    }

    fn others(&self) -> usize {
        self.kept
            .values()
            .filter(|kept| bytes_of(&kept.preview).is_none())
            .count()
    }

    /// Drop the picture, or the other preview, longest out of sight. `false`
    /// when every one of them is on screen, which then costs what it costs.
    fn drop_one(&mut self, picture: bool) -> bool {
        let Some(oldest) = self
            .kept
            .iter()
            .filter(|(_, kept)| {
                kept.used < self.shown_since && bytes_of(&kept.preview).is_some() == picture
            })
            .min_by_key(|(_, kept)| kept.used)
            .map(|(stamp, _)| stamp.clone())
        else {
            return false;
        };
        if let Some(kept) = self.kept.remove(&oldest) {
            self.picture_bytes -= bytes_of(&kept.preview).unwrap_or(0);
        }
        true
    }

    pub(crate) fn clear(&mut self) {
        self.kept.clear();
        self.picture_bytes = 0;
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.kept.is_empty()
    }
}

/// What pictures reduced for drawing hold together: more than a screen of
/// tiles on a large display at twice its scale.
const DRAWN_BYTES: usize = 24 * 1024 * 1024;

/// Made pictures at the very size they are drawn, so that a frame lays their
/// pixels down instead of averaging them again.
pub(crate) struct Thumbnails {
    held: RefCell<Drawn>,
    budget: usize,
}

#[derive(Default)]
struct Drawn {
    /// By where the made picture lies in memory, which stays its own while
    /// this holds it.
    sized: HashMap<usize, Sized>,
    bytes: usize,
    clock: u64,
}

struct Sized {
    made: Arc<Picture>,
    drawn: Picture,
    used: u64,
}

impl Default for Thumbnails {
    fn default() -> Self {
        Self {
            held: RefCell::default(),
            budget: DRAWN_BYTES,
        }
    }
}

impl Thumbnails {
    /// Hand `draw` the picture at `width` by `height` buffer pixels.
    pub(crate) fn drawn(
        &self,
        made: &Arc<Picture>,
        width: i32,
        height: i32,
        draw: impl FnOnce(&Picture),
    ) {
        if (made.width(), made.height()) == (width, height) {
            return draw(made);
        }
        let mut held = self.held.borrow_mut();
        let held = &mut *held;
        held.clock += 1;
        let key = Arc::as_ptr(made) as usize;
        if let Some(kept) = held
            .sized
            .get_mut(&key)
            .filter(|kept| (kept.drawn.width(), kept.drawn.height()) == (width, height))
        {
            kept.used = held.clock;
            return draw(&kept.drawn);
        }
        let Some(drawn) = Canvas::fitted_picture(made, width, height) else {
            return draw(made);
        };
        draw(&drawn);
        held.bytes += size_of_val(drawn.pixels());
        let sized = Sized {
            made: Arc::clone(made),
            drawn,
            used: held.clock,
        };
        if let Some(replaced) = held.sized.insert(key, sized) {
            held.bytes -= size_of_val(replaced.drawn.pixels());
        }
        if held.bytes > self.budget {
            held.make_room(self.budget / 2);
        }
    }
}

impl Drawn {
    /// Drop what was drawn longest ago until `budget` is kept, which is
    /// seldom, because it goes well below what may be held.
    fn make_room(&mut self, budget: usize) {
        let mut oldest: Vec<_> = self
            .sized
            .iter()
            // A picture the window has dropped is of no more use here.
            .map(|(key, sized)| (Arc::strong_count(&sized.made) > 1, sized.used, *key))
            .collect();
        oldest.sort_unstable();
        for (_, _, key) in oldest {
            if self.bytes <= budget {
                break;
            }
            if let Some(dropped) = self.sized.remove(&key) {
                self.bytes -= size_of_val(dropped.drawn.pixels());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn file(name: &str) -> Stamp {
        Stamp::unrevised(PathBuf::from("/pictures").join(name), 1)
    }

    /// A picture of `pixels` pixels, four bytes each.
    fn picture(pixels: usize) -> Preview {
        Preview::Picture(Arc::new(
            Picture::new(i32::try_from(pixels).unwrap(), 1, vec![7; pixels]).unwrap(),
        ))
    }

    fn lines() -> Preview {
        Preview::Lines(vec!["words".into()])
    }

    #[test]
    fn the_picture_longest_out_of_sight_goes_first() {
        let mut cache = Cache::within(3 * 40, 8);
        for name in ["a", "b", "c"] {
            cache.insert(file(name), picture(10), true);
        }
        cache.look_again();
        assert!(cache.show(&file("a"), true));
        cache.look_again();
        cache.insert(file("d"), picture(10), true);
        assert_eq!(cache.get(&file("b")), None, "b was seen longest ago");
        for name in ["a", "c", "d"] {
            assert!(cache.get(&file(name)).is_some(), "{name} is kept");
        }
        assert_eq!(cache.picture_bytes, 3 * 40);
    }

    #[test]
    fn what_is_on_screen_outlives_any_number_of_others() {
        let mut cache = Cache::within(2 * 40, 2);
        cache.insert(file("shown-1"), picture(10), true);
        cache.insert(file("shown-2"), picture(10), true);
        for index in 0..50 {
            cache.look_again();
            assert!(cache.show(&file("shown-1"), true));
            assert!(cache.show(&file("shown-2"), true));
            cache.insert(file(&format!("gone-{index}")), picture(10), true);
            cache.insert(file(&format!("notes-{index}")), lines(), true);
        }
        assert!(cache.get(&file("shown-1")).is_some());
        assert!(cache.get(&file("shown-2")).is_some());
        assert!(
            cache.picture_bytes <= 3 * 40,
            "only the newest arrival stands beside them"
        );
        assert!(cache.others() <= 3);
    }

    #[test]
    fn text_is_counted_apart_from_pictures() {
        let mut cache = Cache::within(40, 3);
        cache.insert(file("photo"), picture(10), true);
        cache.look_again();
        for index in 0..20 {
            cache.insert(file(&format!("notes-{index}")), lines(), true);
            cache.look_again();
        }
        assert!(
            cache.get(&file("photo")).is_some(),
            "text never costs a picture"
        );
        assert_eq!(cache.others(), 3);
    }

    #[test]
    fn replacing_a_picture_weighs_it_once() {
        let mut cache = Cache::within(1000, 3);
        cache.insert(file("photo"), picture(10), true);
        cache.insert(file("photo"), picture(20), true);
        assert_eq!(cache.picture_bytes, 80);
        cache.insert(file("photo"), Preview::Nothing, true);
        assert_eq!(cache.picture_bytes, 0);
        cache.clear();
        assert!(cache.is_empty());
    }

    #[test]
    fn what_a_mark_learnt_answers_a_mark_and_not_a_tile() {
        let mut cache = Cache::default();
        cache.insert(file("notes"), Preview::Nothing, false);
        assert!(cache.show(&file("notes"), false));
        assert!(!cache.show(&file("notes"), true));
        assert_eq!(cache.get(&file("notes")), None);
        assert_eq!(Path::new("/pictures/notes"), file("notes").path);
    }

    #[test]
    fn a_picture_is_reduced_once_for_the_size_it_is_drawn_at() {
        let thumbnails = Thumbnails {
            held: RefCell::default(),
            budget: 3 * 4 * 25,
        };
        let made = |shade: u32| {
            let pixels = (0..100).map(|at| 0xff00_0000 | shade | (at << 8)).collect();
            Arc::new(Picture::new(10, 10, pixels).unwrap())
        };
        let size_of = |picture: &Arc<Picture>, side| {
            let mut size = (0, 0);
            thumbnails.drawn(picture, side, side, |drawn| {
                size = (drawn.width(), drawn.height());
                let wanted = Canvas::fitted_picture(picture, side, side).unwrap();
                assert!(side == 10 || *drawn == wanted);
            });
            size
        };
        let first = made(1);
        assert_eq!(size_of(&first, 10), (10, 10));
        assert!(thumbnails.held.borrow().sized.is_empty(), "drawn as it is");
        assert_eq!(size_of(&first, 5), (5, 5));
        assert_eq!(size_of(&first, 5), (5, 5));
        assert_eq!(thumbnails.held.borrow().sized.len(), 1);
        assert_eq!(size_of(&first, 4), (4, 4), "another scale replaces it");
        assert_eq!(thumbnails.held.borrow().bytes, 4 * 16);

        let others: Vec<_> = (2..9).map(made).collect();
        for other in &others {
            size_of(other, 5);
        }
        let held = thumbnails.held.borrow();
        assert!(held.bytes <= 3 * 4 * 25, "{} bytes", held.bytes);
        assert!(held.sized.contains_key(&(Arc::as_ptr(&others[6]) as usize)));
        assert!(!held.sized.contains_key(&(Arc::as_ptr(&first) as usize)));
    }
}
