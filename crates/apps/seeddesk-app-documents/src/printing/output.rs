//! Print options that transform an existing streamed PDF renderer, independently
//! of printer discovery. Page numbers are one-based and inclusive.

pub use seeddesk_printing::{PageRange, PageSelection};

#[derive(Clone, Debug, PartialEq)]
pub struct OutputOptions {
    pub selection: PageSelection,
    pub reverse: bool,
    pub scale_percent: f64,
    pub pages_per_sheet: u8,
    /// None preserves the queue's default. The scheduler validates a supplied
    /// choice with IPP fidelity; PDF files have no repeated printer copies.
    pub collate: Option<bool>,
}
impl Default for OutputOptions {
    fn default() -> Self {
        Self {
            selection: PageSelection::All,
            reverse: false,
            scale_percent: 100.0,
            pages_per_sheet: 1,
            collate: None,
        }
    }
}
impl OutputOptions {
    pub fn validate(&self) -> Result<(), String> {
        if !self.scale_percent.is_finite()
            || self.scale_percent <= 0.0
            || !matches!(self.pages_per_sheet, 1 | 2 | 4 | 6 | 9 | 16)
        {
            return Err(
                "Choose a positive scale and a supported number of pages per sheet.".into(),
            );
        }
        if let PageSelection::Ranges(ranges) = &self.selection {
            if ranges.is_empty() || ranges.iter().any(|r| r.first == 0 || r.last < r.first) {
                return Err("Choose valid page ranges starting at 1.".into());
            }
        }
        Ok(())
    }
    pub fn pages(&self, count: usize) -> Box<dyn DoubleEndedIterator<Item = usize> + '_> {
        let pages = (0..count).filter(|page| self.selection.contains(page + 1));
        if self.reverse {
            Box::new(pages.rev())
        } else {
            Box::new(pages)
        }
    }
    pub(super) fn grid(&self) -> (usize, usize) {
        match self.pages_per_sheet {
            2 => (1, 2),
            4 => (2, 2),
            6 => (2, 3),
            9 => (3, 3),
            16 => (4, 4),
            _ => (1, 1),
        }
    }
}
