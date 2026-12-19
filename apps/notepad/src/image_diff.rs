//! A frozen comparison has no paths to reopen. Its offsets name just the
//! two encoded pictures needed for the selected revision.
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_media::picture::{self, Format, Picture};
use seeddesk_app_storage::memory;
use std::{fs::File, os::unix::fs::FileExt, path::PathBuf, sync::Arc};

#[derive(Clone)]
pub enum Source {
    Local([PathBuf; 2]),
    Capture(Arc<File>),
}

#[derive(Clone)]
pub struct Revision {
    pub heading: String,
    sides: [Option<(u64, u64)>; 2],
}

fn number(file: &File, at: &mut u64) -> Result<u64, String> {
    let mut word = [0; 8];
    file.read_exact_at(&mut word, *at)
        .map_err(|e| e.to_string())?;
    *at += 8;
    Ok(u64::from_le_bytes(word))
}

fn bytes(file: &File, start: u64, size: u64) -> Result<Vec<u8>, String> {
    let size = usize::try_from(size).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    memory::reserve(&mut buf, size, None).map_err(|e| e.to_string())?;
    buf.resize(size, 0);
    file.read_exact_at(&mut buf, start)
        .map_err(|e| e.to_string())?;
    Ok(buf)
}

impl Source {
    pub fn captured(file: &File) -> bool {
        let mut signature = [0; 8];
        file.read_exact_at(&mut signature, 0).is_ok() && &signature == b"SDPIC001"
    }

    pub fn revisions(&self) -> Result<Vec<Revision>, String> {
        let Self::Capture(file) = self else {
            return Ok(vec![Revision {
                heading: String::new(),
                sides: [None, None],
            }]);
        };
        let invalid = "Invalid picture comparison.";
        let end = file.metadata().map_err(|e| e.to_string())?.len();
        let mut at = 8;
        let mut revisions = Vec::new();
        while at < end {
            let len = number(file, &mut at)?;
            if len > 16384 || len > end.saturating_sub(at) {
                return Err(invalid.into());
            }
            let heading = String::from_utf8_lossy(&bytes(file, at, len)?).into_owned();
            at += len;
            let mut sides = [None, None];
            for side in &mut sides {
                let size = number(file, &mut at)?;
                if size != u64::MAX {
                    *side = Some((at, size));
                    at = at.checked_add(size).filter(|n| *n <= end).ok_or(invalid)?;
                }
            }
            if sides == [None, None] {
                return Err(invalid.into());
            }
            revisions.try_reserve(1).map_err(|e| e.to_string())?;
            revisions.push(Revision { heading, sides });
        }
        if revisions.is_empty() {
            return Err(invalid.into());
        }
        Ok(revisions)
    }

    pub fn load(&self, revision: &Revision) -> Result<Pair, String> {
        let read = |i: usize| -> Result<Option<Vec<u8>>, String> {
            match self {
                Self::Capture(file) => revision.sides[i]
                    .map(|(at, size)| bytes(file, at, size))
                    .transpose(),
                Self::Local(paths) => {
                    let file = seeddesk_app_services::desktop_service::open_call_file(&paths[i])
                        .map_err(|e| e.to_string())?;
                    let len = file.metadata().map_err(|e| e.to_string())?.len();
                    bytes(&file, 0, len).map(Some)
                }
            }
        };
        let left = read(0)?;
        let right = read(1)?;
        let same_file = left == right;
        let decode = |input: Option<Vec<u8>>| -> Result<Option<Image>, String> {
            let Some(data) = input else { return Ok(None) };
            let pixels = picture::decode(
                &data,
                picture::Limits {
                    max_edge: i32::MAX as u32,
                    max_pixels: usize::MAX as u64 / 4,
                },
            )
            .map_err(|e| e.to_string())?;
            Ok(Some(Image {
                pixels,
                format: Format::of(&data).expect("decoded format"),
            }))
        };
        Ok(Pair {
            left: decode(left)?,
            right: decode(right)?,
            same_file,
        })
    }
}

pub struct Image {
    pub pixels: Picture,
    pub format: Format,
}
impl Image {
    pub fn size(&self) -> (i32, i32) {
        (self.pixels.width(), self.pixels.height())
    }
    pub fn at(&self, x: i32, y: i32) -> Option<u32> {
        let (w, h) = self.size();
        (x >= 0 && y >= 0 && x < w && y < h).then(|| self.pixels.pixel(x, y))
    }
}

pub struct Pair {
    pub left: Option<Image>,
    pub right: Option<Image>,
    pub same_file: bool,
}

pub struct Analysis {
    pub count: u64,
    pub total: u64,
    pub regions: Vec<Rect>,
    pub tolerance: u8,
}

pub fn delta(a: u32, b: u32) -> u8 {
    let a = a.to_le_bytes();
    let b = b.to_le_bytes();
    (0..4).map(|i| a[i].abs_diff(b[i])).max().unwrap_or(0)
}

// A noisy picture may have millions of isolated changes. Admit each
// growth against current free memory without a system query per pixel.
fn push<T>(list: &mut Vec<T>, item: T) -> Result<(), String> {
    if list.len() == list.capacity() {
        let extra = list.capacity().max(32);
        memory::reserve(list, extra, None).map_err(|e| e.to_string())?;
    }
    list.push(item);
    Ok(())
}

struct Region {
    bounds: Rect,
    parent: usize,
}
fn root(regions: &mut [Region], mut id: usize) -> usize {
    while regions[id].parent != id {
        let next = regions[id].parent;
        regions[id].parent = regions[next].parent;
        id = next;
    }
    id
}
struct Run {
    start: i32,
    end: i32,
    id: usize,
}

impl Pair {
    pub fn size(&self) -> (i32, i32) {
        let (w, h) = self.left.as_ref().map_or((0, 0), Image::size);
        let (v, k) = self.right.as_ref().map_or((0, 0), Image::size);
        (w.max(v), h.max(k))
    }

    // Merge horizontal runs with every touching run on the last row.
    // A late bridge joins earlier islands; never flood-fill on the stack.
    pub fn analyze(&self, tolerance: u8) -> Result<Analysis, String> {
        let mut regions: Vec<Region> = Vec::new();
        let (mut prev, mut row) = (Vec::<Run>::new(), Vec::<Run>::new());
        let mut total = 0u64;
        let mut count = 0u64;
        fn pixels(side: &Option<Image>, y: i32) -> &[u32] {
            side.as_ref()
                .filter(|im| y < im.pixels.height())
                .map_or(&[], |im| im.pixels.span(y, 0, im.pixels.width()))
        }
        for y in 0..self.size().1 {
            let (left, right) = (pixels(&self.left, y), pixels(&self.right, y));
            let width = left.len().max(right.len()) as i32;
            total += width as u64;
            let changed = |x: i32| match (left.get(x as usize), right.get(x as usize)) {
                (Some(a), Some(b)) => delta(*a, *b) > tolerance,
                _ => true,
            };
            let (mut x, mut from) = (0, 0);
            row.clear();
            while x < width {
                if !changed(x) {
                    x += 1;
                    continue;
                }
                let start = x;
                x += 1;
                while x < width && changed(x) {
                    x += 1;
                }
                count += (x - start) as u64;
                while from < prev.len() && prev[from].end < start {
                    from += 1;
                }
                let mut bounds = Rect::new(start, y, x - start, 1);
                let mut group: Option<usize> = None;
                for run in prev[from..].iter().take_while(|run| run.start <= x) {
                    let id = root(&mut regions, run.id);
                    bounds = bounds.union(regions[id].bounds);
                    group = Some(match group {
                        None => id,
                        Some(other) => {
                            regions[id.max(other)].parent = id.min(other);
                            id.min(other)
                        }
                    });
                }
                let id = if let Some(id) = group {
                    regions[id].bounds = bounds;
                    id
                } else {
                    let id = regions.len();
                    push(&mut regions, Region { bounds, parent: id })?;
                    id
                };
                push(&mut row, Run { start, end: x, id })?;
            }
            std::mem::swap(&mut prev, &mut row);
        }
        let mut distinct = Vec::new();
        for (id, region) in regions.into_iter().enumerate() {
            if id == region.parent {
                push(&mut distinct, region.bounds)?;
            }
        }
        Ok(Analysis {
            count,
            total,
            regions: distinct,
            tolerance,
        })
    }
}

#[cfg(test)]
pub fn sample(width: i32, pixels: &[u32]) -> Option<Image> {
    Some(Image {
        pixels: Picture::new(width, pixels.len() as i32 / width, pixels.to_vec()).unwrap(),
        format: Format::Png,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn image_scan_merges_diagonal_bridges_and_counts_alpha() {
        let pair = Pair {
            left: sample(5, &[0; 10]),
            right: sample(5, &[1, 0, 2, 0, 1 << 24, 0, 3, 0, 0, 0]),
            same_file: false,
        };
        let a = pair.analyze(0).unwrap();
        assert_eq!((a.count, a.total), (4, 10));
        assert_eq!(a.regions, [Rect::new(0, 0, 3, 2), Rect::new(4, 0, 1, 1)]);
        let b = pair.analyze(1).unwrap();
        assert_eq!((b.count, b.regions.len()), (2, 1));
        assert_eq!(pair.analyze(3).unwrap().count, 0);
    }

    #[test]
    fn image_unequal_extents_exclude_empty_corners_even_at_maximum_tolerance() {
        let mut pair = Pair {
            left: sample(4, &[0; 4]),
            right: sample(1, &[0; 3]),
            same_file: false,
        };
        let a = pair.analyze(255).unwrap();
        assert_eq!((a.count, a.total), (5, 6));
        assert_eq!(a.regions, [Rect::new(0, 0, 4, 3)]);
        pair.right = None;
        let a = pair.analyze(255).unwrap();
        assert_eq!((a.count, a.total), (4, 4));
    }
    #[test]
    fn image_capture_rejects_a_truncated_second_revision() {
        let dir = seeddesk_app_storage::test_support::Directory::new("np-image-truncated");
        let path = dir.join("capture");
        let mut data = b"SDPIC001".to_vec();
        data.extend(0u64.to_le_bytes());
        data.extend(u64::MAX.to_le_bytes());
        data.extend(1u64.to_le_bytes());
        data.push(1);
        data.extend(0u64.to_le_bytes());
        data.extend((u64::MAX - 1).to_le_bytes());
        seeddesk_atomic_file::write(&path, data).unwrap();
        let file = File::open(path).unwrap();
        assert!(Source::captured(&file));
        assert!(Source::Capture(Arc::new(file)).revisions().is_err());
    }
}
