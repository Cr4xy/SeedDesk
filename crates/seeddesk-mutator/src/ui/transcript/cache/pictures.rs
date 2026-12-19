use super::super::support::*;

/// A finite demand set, reserved before decoding and pinned until the reader
/// changes it. Drawing is a lookup and worker completion never changes demand.
#[derive(Debug, Default)]
pub(crate) struct TranscriptPictureCache {
    entries: Vec<CachedTranscriptPicture>,
    retained_bytes: usize,
    demand_key: Option<u64>,
    pub(crate) generation: uuid::Uuid,
    #[cfg(test)]
    pub(crate) decodes: usize,
}

#[derive(Debug)]
struct CachedTranscriptPicture {
    path: PathBuf,
    state: CachedTranscriptPictureState,
    retained_bytes: usize,
    image_reservation: usize,
}

#[derive(Debug)]
enum CachedTranscriptPictureState {
    PendingVideo,
    Complete(Option<Arc<DrawnPicture>>),
}

impl TranscriptPictureCache {
    pub(crate) fn allocation_bytes(&self) -> usize {
        self.retained_bytes.saturating_add(
            mem::size_of::<CachedTranscriptPicture>().saturating_mul(self.entries.capacity()),
        )
    }

    pub(crate) fn release(&mut self) -> usize {
        let released = self.allocation_bytes();
        self.entries = Vec::new();
        self.retained_bytes = 0;
        self.demand_key = None;
        self.generation = uuid::Uuid::new_v4();
        released
    }

    pub(crate) fn drawn(&self, path: &Path) -> Option<Arc<DrawnPicture>> {
        self.entries
            .iter()
            .find(|entry| entry.path == path)
            .and_then(|entry| match &entry.state {
                CachedTranscriptPictureState::PendingVideo => None,
                CachedTranscriptPictureState::Complete(drawn) => drawn.clone(),
            })
    }

    pub(crate) fn has_demand_key(&self, key: u64) -> bool {
        self.demand_key == Some(key)
    }

    /// `paths` is in visible-first, then nearest-offscreen order. Reserve the
    /// maximum sampled RGB size for every admitted path, including pending
    /// work and failed files. A single oversized entry remains supported.
    pub(crate) fn demand(&mut self, key: u64, paths: impl IntoIterator<Item = PathBuf>) -> bool {
        if self.has_demand_key(key) {
            return false;
        }
        self.demand_key = Some(key);
        self.generation = uuid::Uuid::new_v4();
        let sampled_width = PICTURE_MAX_WIDTH
            .saturating_mul(crate::PICTURE_SAMPLE)
            .max(1) as usize;
        let sampled_height = (PICTURE_ROWS * input_line_height() - PICTURE_INSET * 2)
            .saturating_mul(crate::PICTURE_SAMPLE)
            .max(1) as usize;
        let image_reservation = sampled_width
            .saturating_mul(sampled_height)
            .saturating_mul(3);
        let mut admitted: Vec<PathBuf> = Vec::new();
        let mut reserved = 0_usize;
        for path in paths {
            if admitted.contains(&path) {
                continue;
            }
            // Include both the retained entry and the Vec slot. Reserving
            // capacity exactly below keeps the accounting conservative.
            let image_reservation = self
                .entries
                .iter()
                .find(|entry| entry.path == path)
                .map_or(image_reservation, |entry| {
                    image_reservation.max(entry.image_reservation)
                });
            let bytes = image_reservation
                .saturating_add(path.as_os_str().len())
                .saturating_add(mem::size_of::<CachedTranscriptPicture>() * 2);
            if !admitted.is_empty()
                && reserved.saturating_add(bytes) > MAX_TRANSCRIPT_PICTURE_CACHE_BYTES
            {
                continue;
            }
            if admitted.try_reserve_exact(1).is_err() {
                break;
            }
            reserved = reserved.saturating_add(bytes);
            admitted.push(path);
        }
        let mut old = mem::take(&mut self.entries);
        self.retained_bytes = 0;
        let evicted = old.iter().any(|entry| {
            !admitted.contains(&entry.path)
                && matches!(entry.state, CachedTranscriptPictureState::Complete(Some(_)))
        });
        if self.entries.try_reserve_exact(admitted.len()).is_err() {
            return evicted;
        }
        for path in admitted {
            let entry = if let Some(index) = old.iter().position(|entry| entry.path == path) {
                old.swap_remove(index)
            } else {
                let retained_bytes = path.as_os_str().len();
                CachedTranscriptPicture {
                    path,
                    state: CachedTranscriptPictureState::PendingVideo,
                    retained_bytes,
                    image_reservation,
                }
            };
            self.retained_bytes = self.retained_bytes.saturating_add(entry.retained_bytes);
            self.entries.push(entry);
        }
        evicted
    }

    pub(crate) fn pending_video(&self) -> Option<&Path> {
        self.entries.iter().find_map(|entry| {
            matches!(entry.state, CachedTranscriptPictureState::PendingVideo)
                .then_some(entry.path.as_path())
        })
    }

    /// The generation fences a released or reprioritized demand set, even
    /// when a later set asks for the same path in the same chat.
    pub(crate) fn complete_video(
        &mut self,
        generation: uuid::Uuid,
        path: &Path,
        drawn: Option<DrawnPicture>,
    ) -> bool {
        if generation != self.generation {
            return false;
        }
        let Some(entry) = self.entries.iter_mut().find(|entry| {
            entry.path == path && matches!(entry.state, CachedTranscriptPictureState::PendingVideo)
        }) else {
            return false;
        };
        #[cfg(test)]
        {
            self.decodes = self.decodes.saturating_add(1);
        }
        let drawn = drawn
            .filter(|picture| picture.image.rgb.capacity() <= entry.image_reservation)
            .map(Arc::new);
        let bytes = drawn
            .as_ref()
            .map_or(0, |picture| picture.image.rgb.capacity());
        entry.state = CachedTranscriptPictureState::Complete(drawn);
        entry.retained_bytes = entry.retained_bytes.saturating_add(bytes);
        self.retained_bytes = self.retained_bytes.saturating_add(bytes);
        true
    }

    /// Carry an already-decoded sent draft into the next demand set.
    pub(crate) fn prime(&mut self, path: &Path, drawn: DrawnPicture) {
        if self.entries.iter().any(|entry| entry.path == path) {
            let _ = self.complete_video(self.generation, path, Some(drawn));
            return;
        }
        let retained_bytes = path
            .as_os_str()
            .len()
            .saturating_add(drawn.image.rgb.capacity());
        if self.entries.try_reserve_exact(1).is_err() {
            return;
        }
        self.entries.push(CachedTranscriptPicture {
            image_reservation: drawn.image.rgb.capacity(),
            path: path.to_path_buf(),
            state: CachedTranscriptPictureState::Complete(Some(Arc::new(drawn))),
            retained_bytes,
        });
        self.retained_bytes = self.retained_bytes.saturating_add(retained_bytes);
        while self.entries.len() > 1 && self.allocation_bytes() > MAX_TRANSCRIPT_PICTURE_CACHE_BYTES
        {
            let removed = self.entries.remove(0);
            self.retained_bytes = self.retained_bytes.saturating_sub(removed.retained_bytes);
        }
    }
}
