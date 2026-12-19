//! Shared print page selection. Numbers are one-based and inclusive.

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PageRange {
    pub first: usize,
    pub last: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PageSelection {
    #[default]
    All,
    Ranges(Vec<PageRange>),
}
impl PageSelection {
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.trim().is_empty() {
            return Ok(Self::All);
        }
        let mut ranges = Vec::new();
        for part in text.split(',') {
            let (first, last) = part
                .trim()
                .split_once('-')
                .unwrap_or((part.trim(), part.trim()));
            let first = first
                .trim()
                .parse::<usize>()
                .map_err(|_| "Enter page numbers or ranges such as 1, 3-5.")?;
            let last = last
                .trim()
                .parse::<usize>()
                .map_err(|_| "Enter page numbers or ranges such as 1, 3-5.")?;
            if first == 0 || first > last {
                return Err("Page ranges start at 1 and end at or after their first page.".into());
            }
            ranges.push(PageRange { first, last });
        }
        ranges.sort_by_key(|r| r.first);
        let mut normalized: Vec<PageRange> = Vec::new();
        for range in ranges {
            if let Some(previous) = normalized
                .last_mut()
                .filter(|r| range.first <= r.last.saturating_add(1))
            {
                previous.last = previous.last.max(range.last);
            } else {
                normalized.push(range);
            }
        }
        Ok(Self::Ranges(normalized))
    }
    /// Count the selected union within a real document without expanding it
    /// into one index per page. Public ranges may overlap or be out of order.
    pub fn count_in(&self, total_pages: usize) -> usize {
        let Self::Ranges(ranges) = self else {
            return total_pages;
        };
        let mut clipped: Vec<_> = ranges
            .iter()
            .filter_map(|range| {
                let first = range.first.max(1);
                let last = range.last.min(total_pages);
                (first <= last).then_some(PageRange { first, last })
            })
            .collect();
        clipped.sort_by_key(|range| range.first);
        let mut count = 0;
        let mut previous: Option<PageRange> = None;
        for range in clipped {
            if let Some(previous) = previous
                .as_mut()
                .filter(|previous| range.first <= previous.last.saturating_add(1))
            {
                previous.last = previous.last.max(range.last);
            } else if let Some(previous) = previous.replace(range) {
                count += previous.last - previous.first + 1;
            }
        }
        count + previous.map_or(0, |range| range.last - range.first + 1)
    }

    pub fn contains(&self, page: usize) -> bool {
        match self {
            Self::All => true,
            Self::Ranges(ranges) => ranges
                .iter()
                .any(|range| (range.first..=range.last).contains(&page)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_clips_and_unions_public_ranges_without_enumerating_document_pages() {
        let pages = PageSelection::Ranges(vec![
            PageRange {
                first: 8,
                last: 100,
            },
            PageRange { first: 2, last: 4 },
            PageRange { first: 3, last: 8 },
            PageRange { first: 0, last: 1 },
            PageRange { first: 9, last: 3 },
        ]);
        assert_eq!(pages.count_in(0), 0);
        assert_eq!(pages.count_in(10), 10);
        assert_eq!(pages.count_in(200), 100);
        assert_eq!(PageSelection::All.count_in(usize::MAX), usize::MAX);
        assert_eq!(
            PageSelection::Ranges(vec![PageRange {
                first: usize::MAX,
                last: usize::MAX
            }])
            .count_in(usize::MAX),
            1
        );
        assert_eq!(
            PageSelection::Ranges(vec![PageRange {
                first: 1,
                last: usize::MAX
            }])
            .count_in(usize::MAX),
            usize::MAX
        );
        let normalized = PageSelection::parse("7-9, 2-4,3-6,12").unwrap();
        assert_eq!(normalized.count_in(8), 7);
        assert!(normalized.contains(2));
        assert!(!normalized.contains(10));
        assert!(PageSelection::parse("0-2").is_err());
        assert!(PageSelection::parse("4-2").is_err());
        assert_eq!(PageSelection::parse(" ").unwrap(), PageSelection::All);
    }
}
