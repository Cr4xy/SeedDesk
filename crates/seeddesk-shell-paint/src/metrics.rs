//! Thread-local request samples shared by runtime and painters.
use seeddesk_core::performance::GenerationSample;
use std::{cell::RefCell, collections::BTreeMap, time::Instant};
pub const SAMPLE_GLYPH_RASTERIZE: &str = "glyph.rasterize";
pub const SAMPLE_TEXT_RASTERIZE: &str = "text.rasterize";

thread_local! {
    static SAMPLES: RefCell<BTreeMap<&'static str, GenerationSample>> =
        const { RefCell::new(BTreeMap::new()) };
}

pub fn measured(name: &'static str) -> Measured {
    Measured {
        name,
        started: seeddesk_core::clock::measurement(),
    }
}

pub struct Measured {
    pub name: &'static str,
    pub started: Instant,
}

impl Drop for Measured {
    fn drop(&mut self) {
        let elapsed = u64::try_from(seeddesk_core::clock::measured_since(self.started).as_nanos())
            .unwrap_or(u64::MAX);
        let name = self.name;
        SAMPLES.with(|samples| {
            let mut samples = samples.borrow_mut();
            let sample = samples.entry(name).or_insert_with(|| GenerationSample {
                name: name.to_owned(),
                count: 0,
                total_ns: 0,
                max_ns: 0,
            });
            sample.count = sample.count.saturating_add(1);
            sample.total_ns = sample.total_ns.saturating_add(elapsed);
            sample.max_ns = sample.max_ns.max(elapsed);
        });
    }
}

/// Always drains so unattached work never bleeds into the next request's samples.
pub fn take_samples() -> Vec<GenerationSample> {
    SAMPLES.with(|samples| {
        std::mem::take(&mut *samples.borrow_mut())
            .into_values()
            .collect()
    })
}
