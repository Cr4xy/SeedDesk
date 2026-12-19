//! Reads hidden context lines and full file versions from a companion whole-file capture whose diff
//! --git sections match the patch in order, one single-hunk section per file.
//! Expanding a gap rewrites the on-screen patch text as Git would (merging adjacent hunks when
//! their gap closes) so downstream patch parsers handle numbers and colors unchanged.

use std::{fs::File, ops::Range, os::unix::fs::FileExt};

/// The largest section read back whole, which bounds what showing more of
/// one file or opening one version holds in memory. A text file beyond it
/// still shows its changes; only the rest of it is not offered.
const SECTION_BYTES: u64 = 64 * 1024 * 1024;

/// How much of each line the index looks at: enough for any hunk header's
/// numbers and a line naming a commit, however long the line goes on.
const LINE_HEAD: usize = 512;

const INDEX_CHUNK: usize = 1024 * 1024;

/// How many lines one press shows on each side of a gap.
pub const STEP: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Section {
    bytes: Range<u64>,
    /// How many lines the versions before and after the change hold, when
    /// the section is the single hunk a whole-file comparison makes of it.
    lines: Option<(usize, usize)>,
    /// The last line before the section that is not Git's own, such as the
    /// one naming the commit the section belongs to.
    heading: Option<String>,
}

pub struct WholeFile {
    capture: File,
    sections: Vec<Section>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Before,
    After,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Version {
    text: String,
    starts: Vec<usize>,
    missing_newline: bool,
}

impl Version {
    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    /// Line `number`, counted from one, without its line break.
    pub fn line(&self, number: usize) -> &str {
        // Every line is kept with a line break after it.
        let start = self.starts[number - 1];
        let end = self.starts.get(number).copied().unwrap_or(self.text.len());
        &self.text[start..end - 1]
    }

    pub fn text(&self) -> &str {
        if self.missing_newline {
            self.text.strip_suffix('\n').unwrap_or(&self.text)
        } else {
            &self.text
        }
    }
}

/// Lines Git writes about a file rather than of it, which are never the line
/// naming what a section belongs to.
const GIT_METADATA: &[&str] = &[
    "diff ",
    "index ",
    "--- ",
    "+++ ",
    "old mode ",
    "new mode ",
    "deleted file mode ",
    "new file mode ",
    "similarity index ",
    "dissimilarity index ",
    "rename from ",
    "rename to ",
    "copy from ",
    "copy to ",
    "Binary files ",
    "GIT binary patch",
    "remerge ",
    "\\",
];

impl WholeFile {
    pub fn index(capture: File) -> Result<Self, String> {
        let total = capture.metadata().map_err(|e| e.to_string())?.len();
        let mut indexer = Indexer::default();
        let mut chunk = vec![0; INDEX_CHUNK];
        let mut at = 0;
        let mut head = Vec::with_capacity(LINE_HEAD);
        let mut line_start = 0;
        while at < total {
            let size = (total - at).min(INDEX_CHUNK as u64) as usize;
            capture
                .read_exact_at(&mut chunk[..size], at)
                .map_err(|e| e.to_string())?;
            for (index, byte) in chunk[..size].iter().enumerate() {
                if *byte == b'\n' {
                    indexer.line(&head, line_start);
                    head.clear();
                    line_start = at + index as u64 + 1;
                } else if head.len() < LINE_HEAD {
                    head.push(*byte);
                }
            }
            at += size as u64;
        }
        if line_start < total {
            indexer.line(&head, line_start);
        }
        let mut sections = indexer.sections;
        if let Some(last) = sections.last_mut() {
            last.bytes.end = total;
        }
        Ok(Self { capture, sections })
    }

    pub fn after_lines(&self, section: usize) -> Option<usize> {
        self.sections.get(section)?.lines.map(|(_, after)| after)
    }

    pub fn heading(&self, section: usize) -> Option<&str> {
        self.sections.get(section)?.heading.as_deref()
    }

    pub fn version(&self, section: usize, side: Side) -> Result<Version, String> {
        let unreadable = || crate::messages::text("This part of the file was not captured.");
        let section = self.sections.get(section).ok_or_else(unreadable)?;
        let (before, after) = section.lines.ok_or_else(unreadable)?;
        let size = section.bytes.end - section.bytes.start;
        if size > SECTION_BYTES {
            return Err(crate::messages::text("This file is too large to show more of it.").into());
        }
        let mut bytes = vec![0; size as usize];
        self.capture
            .read_exact_at(&mut bytes, section.bytes.start)
            .map_err(|e| e.to_string())?;
        let body = std::str::from_utf8(&bytes)
            .map_err(|_| crate::messages::text("This file is not text."))?;
        let version = read_version(body, side);
        let expected = if side == Side::Before { before } else { after };
        if version.line_count() != expected {
            return Err(unreadable().into());
        }
        Ok(version)
    }
}

#[derive(Default)]
struct Indexer {
    sections: Vec<Section>,
    heading: Option<String>,
    hunks: usize,
}

impl Indexer {
    fn line(&mut self, head: &[u8], start: u64) {
        let head = String::from_utf8_lossy(head);
        let head = head.strip_suffix('\r').unwrap_or(&head);
        if head.starts_with("diff --git ") {
            if let Some(last) = self.sections.last_mut() {
                last.bytes.end = start;
            }
            self.sections.push(Section {
                bytes: start..start,
                lines: None,
                heading: self.heading.clone(),
            });
            self.hunks = 0;
            return;
        }
        let Some(section) = self.sections.last_mut() else {
            self.heading = Some(head.to_owned());
            return;
        };
        if head.starts_with("@@ ") {
            self.hunks += 1;
            section.lines = (self.hunks == 1)
                .then(|| crate::app::snapshot::hunk(head))
                .flatten()
                .map(|(old, new)| (old.1, new.1));
            return;
        }
        let in_hunk = self.hunks > 0 && head.starts_with([' ', '+', '-']);
        if !in_hunk && !GIT_METADATA.iter().any(|known| head.starts_with(known)) {
            self.heading = Some(head.to_owned());
        }
    }
}

fn read_version(body: &str, side: Side) -> Version {
    let mut text = String::new();
    let mut starts = Vec::new();
    let mut missing_newline = false;
    let mut in_hunk = false;
    let mut last_ours = false;
    for fragment in body.split_inclusive('\n') {
        let line = fragment.strip_suffix('\n').unwrap_or(fragment);
        if !in_hunk {
            in_hunk = line.starts_with("@@ ");
            continue;
        }
        let ours = match line.as_bytes().first() {
            Some(b' ') => true,
            Some(b'-') => side == Side::Before,
            Some(b'+') => side == Side::After,
            Some(b'\\') => {
                missing_newline |= last_ours;
                continue;
            }
            _ => break,
        };
        last_ours = ours;
        if ours {
            starts.push(text.len());
            text.push_str(&line[1..]);
            text.push('\n');
        }
    }
    Version {
        text,
        starts,
        missing_newline,
    }
}

/// One hunk of a part's patch text whose header that part holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    /// The header line's bytes in the part's text, its line break included.
    pub header: Range<usize>,
    /// The first line of each version the hunk covers, and how many it does.
    /// A version the hunk covers no line of starts at the line after it.
    pub old: (usize, usize),
    pub new: (usize, usize),
    /// Where the hunk's last line ends in the part's text, once it has.
    pub end: Option<usize>,
}

/// Unchanged lines between two hunks of one file, or before its first or
/// after its last, that the part does not show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap {
    /// The line of the right side the gap is opened from: the header of the
    /// hunk below it, or the note after the file's last hunk.
    pub line: usize,
    pub section: usize,
    /// The hidden lines, numbered in the version after the change.
    pub first: usize,
    pub last: usize,
    /// The number the first hidden line has in the version before it.
    pub old_first: usize,
    /// The hunk ending just above the gap, when the part holds all of it.
    pub above: Option<Hunk>,
    /// The hunk starting just below it, when the part holds its header.
    pub below: Option<Hunk>,
    /// Where in the part's text the gap stands.
    pub at: usize,
}

impl Gap {
    pub fn hidden(&self) -> usize {
        self.last + 1 - self.first
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Amount {
    /// This many lines on each side the gap can grow from.
    Lines(usize),
    All,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Expanded {
    pub text: String,
    /// The right side's line that now stands where the gap's own line stood,
    /// which the window keeps where it was.
    pub anchor: usize,
}

/// The header of a hunk covering `old` and `new`, followed by `tail`: what
/// stood after the closing `@@` of the header it replaces, line break
/// included.
fn header(old: (usize, usize), new: (usize, usize), tail: &str) -> String {
    let start = |(first, count): (usize, usize)| {
        if count == 0 {
            first.saturating_sub(1)
        } else {
            first
        }
    };
    format!(
        "@@ -{},{} +{},{} @@{tail}",
        start(old),
        old.1,
        start(new),
        new.1
    )
}

fn tail(line: &str) -> &str {
    line.get(2..)
        .and_then(|rest| rest.find("@@"))
        .map_or("\n", |close| &line[close + 4..])
}

fn context(version: &Version, first: usize, last: usize) -> String {
    let mut text = String::new();
    for number in first..=last {
        text.push(' ');
        text.push_str(version.line(number));
        text.push('\n');
    }
    if last == version.line_count() && version.missing_newline {
        text.push_str("\\ No newline at end of file\n");
    }
    text
}

/// `text`, the patch text of one part, with `amount` more of `gap` shown
/// from `version`, the section's version after the change.
pub fn expand(text: &str, gap: &Gap, version: &Version, amount: Amount) -> Expanded {
    let hidden = gap.hidden();
    let step = match amount {
        Amount::Lines(lines) => lines.max(1),
        Amount::All => hidden,
    };
    let old = |number: usize| gap.old_first + (number - gap.first);
    let above = gap.above.as_ref().filter(|hunk| hunk.end.is_some());
    let grow_above = |hunk: &Hunk, added: usize| {
        header(
            (hunk.old.0, hunk.old.1 + added),
            (hunk.new.0, hunk.new.1 + added),
            tail(&text[hunk.header.clone()]),
        )
    };
    let mut out = String::with_capacity(text.len() + step * 2 * 80);
    match (&gap.below, above) {
        (Some(below), Some(above)) if hidden <= 2 * step => {
            let end = above.end.unwrap_or(above.header.end);
            out.push_str(&text[..above.header.start]);
            out.push_str(&header(
                (above.old.0, above.old.1 + hidden + below.old.1),
                (above.new.0, above.new.1 + hidden + below.new.1),
                tail(&text[above.header.clone()]),
            ));
            out.push_str(&text[above.header.end..end]);
            out.push_str(&context(version, gap.first, gap.last));
            out.push_str(&text[below.header.end..]);
            Expanded {
                text: out,
                anchor: gap.line,
            }
        }
        (Some(below), above) => {
            let up = step.min(hidden);
            let down = above.map_or(0, |_| step.min(hidden - up));
            let mut anchor = gap.line;
            match above {
                Some(above) if down > 0 => {
                    let end = above.end.unwrap_or(above.header.end);
                    out.push_str(&text[..above.header.start]);
                    out.push_str(&grow_above(above, down));
                    out.push_str(&text[above.header.end..end]);
                    out.push_str(&context(version, gap.first, gap.first + down - 1));
                    out.push_str(&text[end..below.header.start]);
                    anchor += down;
                }
                _ => out.push_str(&text[..below.header.start]),
            }
            let first = gap.last + 1 - up;
            out.push_str(&header(
                (old(first), below.old.1 + up),
                (first, below.new.1 + up),
                tail(&text[below.header.clone()]),
            ));
            out.push_str(&context(version, first, gap.last));
            out.push_str(&text[below.header.end..]);
            Expanded { text: out, anchor }
        }
        // After a file's last hunk, append context into above if its header is in this part, or
        // emit a new hunk.
        (None, above) => {
            let shown = step.min(hidden);
            let last = gap.first + shown - 1;
            match above {
                Some(above) => {
                    let end = above.end.unwrap_or(above.header.end);
                    out.push_str(&text[..above.header.start]);
                    out.push_str(&grow_above(above, shown));
                    out.push_str(&text[above.header.end..end]);
                    out.push_str(&context(version, gap.first, last));
                    out.push_str(&text[end..]);
                }
                None => {
                    out.push_str(&text[..gap.at]);
                    out.push_str(&header((gap.old_first, shown), (gap.first, shown), "\n"));
                    out.push_str(&context(version, gap.first, last));
                    out.push_str(&text[gap.at..]);
                }
            }
            Expanded {
                text: out,
                anchor: gap.line,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn whole(text: &str) -> WholeFile {
        let mut file = tempfile_with(text);
        file.flush().unwrap();
        WholeFile::index(file).unwrap()
    }

    fn tempfile_with(text: &str) -> File {
        let scratch = seeddesk_app_storage::test_support::Directory::new("np-whole");
        let path = scratch.join("whole");
        seeddesk_atomic_file::write(&path, text).unwrap();
        let file = File::open(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        file
    }

    const TWO_SECTIONS: &str = "Commit 1a2b3c: first\n\
        diff --git a/f b/f\n\
        index 1..2 100644\n\
        --- a/f\n\
        +++ b/f\n\
        @@ -1,3 +1,3 @@\n \
        one\n\
        -two\n\
        +TWO\n \
        three\n\
        Uncommitted change\n\
        diff --git a/f b/f\n\
        --- a/f\n\
        +++ b/f\n\
        @@ -1,3 +1,4 @@\n \
        one\n \
        TWO\n \
        three\n\
        +four\n\
        \\ No newline at end of file\n";

    #[test]
    fn each_section_is_found_with_its_heading_and_both_versions() {
        let index = whole(TWO_SECTIONS);
        assert_eq!(index.sections.len(), 2);
        assert_eq!(index.heading(0), Some("Commit 1a2b3c: first"));
        assert_eq!(index.heading(1), Some("Uncommitted change"));
        assert_eq!(index.after_lines(0), Some(3));
        assert_eq!(index.after_lines(1), Some(4));
        let before = index.version(0, Side::Before).unwrap();
        assert_eq!(before.text(), "one\ntwo\nthree\n");
        let after = index.version(1, Side::After).unwrap();
        assert_eq!(after.text(), "one\nTWO\nthree\nfour");
        assert_eq!((after.line_count(), after.line(4)), (4, "four"));
        assert!(index.version(2, Side::After).is_err());
    }

    #[test]
    fn a_section_split_into_several_hunks_offers_nothing() {
        let index = whole("diff --git a/f b/f\n@@ -1 +1 @@\n-a\n+b\n@@ -9 +9 @@\n-c\n+d\n");
        assert_eq!(index.after_lines(0), None);
        assert!(index.version(0, Side::After).is_err());
    }

    fn numbered(count: usize) -> Version {
        let text: String = (1..=count).map(|n| format!("l{n}\n")).collect();
        read_version(
            &format!(
                "@@ -1,{count} +1,{count} @@\n{}",
                text.lines().map(|l| format!(" {l}\n")).collect::<String>()
            ),
            Side::After,
        )
    }

    fn hunk(text: &str, header: &str, old: (usize, usize), new: (usize, usize)) -> Hunk {
        let start = text.find(header).unwrap();
        let header_end = start + header.len() + 1;
        let end = text[header_end..]
            .find("\n@@")
            .map_or(text.len(), |at| header_end + at + 1);
        Hunk {
            header: start..header_end,
            old,
            new,
            end: Some(end),
        }
    }

    #[test]
    fn a_small_gap_between_two_hunks_closes_into_one() {
        let version = numbered(12);
        let text = "@@ -2,2 +2,2 @@ fn a\n-x\n+l2\n l3\n@@ -8,2 +8,2 @@ fn b\n l8\n-y\n+l9\n";
        let gap = Gap {
            line: 4,
            section: 0,
            first: 4,
            last: 7,
            old_first: 4,
            above: Some(hunk(text, "@@ -2,2 +2,2 @@ fn a", (2, 2), (2, 2))),
            below: Some(hunk(text, "@@ -8,2 +8,2 @@ fn b", (8, 2), (8, 2))),
            at: text.find("@@ -8").unwrap(),
        };
        let expanded = expand(text, &gap, &version, Amount::Lines(STEP));
        assert_eq!(
            expanded.text,
            "@@ -2,8 +2,8 @@ fn a\n-x\n+l2\n l3\n l4\n l5\n l6\n l7\n l8\n-y\n+l9\n"
        );
        assert_eq!(expanded.anchor, 4);
    }

    #[test]
    fn a_large_gap_grows_from_both_of_its_ends() {
        let version = numbered(100);
        let text = "@@ -2 +2 @@\n-x\n+l2\n@@ -90 +90 @@\n-y\n+l90\n";
        let gap = Gap {
            line: 3,
            section: 0,
            first: 3,
            last: 89,
            old_first: 3,
            above: Some(hunk(text, "@@ -2 +2 @@", (2, 1), (2, 1))),
            below: Some(hunk(text, "@@ -90 +90 @@", (90, 1), (90, 1))),
            at: text.find("@@ -90").unwrap(),
        };
        let expanded = expand(text, &gap, &version, Amount::Lines(2));
        assert_eq!(
            expanded.text,
            "@@ -2,3 +2,3 @@\n-x\n+l2\n l3\n l4\n@@ -88,3 +88,3 @@\n l88\n l89\n-y\n+l90\n"
        );
        assert_eq!(expanded.anchor, 5, "the header keeps its place");
    }

    #[test]
    fn lines_above_a_file_s_first_hunk_come_in_above_it() {
        let version = numbered(10);
        let text = "diff --git a/f b/f\n@@ -5,0 +6,1 @@\n+l6\n";
        let gap = Gap {
            line: 1,
            section: 0,
            first: 1,
            last: 5,
            old_first: 1,
            above: None,
            below: Some(Hunk {
                header: 19..35,
                old: (6, 0),
                new: (6, 1),
                end: Some(text.len()),
            }),
            at: 19,
        };
        let expanded = expand(text, &gap, &version, Amount::Lines(3));
        assert_eq!(
            expanded.text,
            "diff --git a/f b/f\n@@ -3,3 +3,4 @@\n l3\n l4\n l5\n+l6\n"
        );
        let all = expand(text, &gap, &version, Amount::All);
        assert_eq!(
            all.text,
            "diff --git a/f b/f\n@@ -1,5 +1,6 @@\n l1\n l2\n l3\n l4\n l5\n+l6\n"
        );
    }

    #[test]
    fn lines_after_a_file_s_last_hunk_join_it_or_start_one_of_their_own() {
        let mut version = numbered(4);
        version.missing_newline = true;
        let text = "@@ -1 +1 @@\n-x\n+l1\nCommit next\n";
        let joined = Gap {
            line: 2,
            section: 0,
            first: 2,
            last: 4,
            old_first: 2,
            above: Some(hunk(text, "@@ -1 +1 @@", (1, 1), (1, 1))),
            below: None,
            at: text.find("Commit").unwrap(),
        };
        let mut above = joined.above.clone().unwrap();
        above.end = Some(joined.at);
        let joined = Gap {
            above: Some(above),
            ..joined
        };
        assert_eq!(
            expand(text, &joined, &version, Amount::All).text,
            "@@ -1,4 +1,4 @@\n-x\n+l1\n l2\n l3\n l4\n\\ No newline at end of file\nCommit next\n"
        );
        let own = Gap {
            above: None,
            ..joined.clone()
        };
        assert_eq!(
            expand(text, &own, &version, Amount::Lines(2)).text,
            "@@ -1 +1 @@\n-x\n+l1\n@@ -2,2 +2,2 @@\n l2\n l3\nCommit next\n"
        );
    }

    #[test]
    fn a_header_keeps_what_follows_its_numbers() {
        assert_eq!(tail("@@ -1,2 +1,3 @@ fn main() {\n"), " fn main() {\n");
        assert_eq!(tail("@@ -1 +1 @@\n"), "\n");
        assert_eq!(header((5, 0), (5, 2), "\n"), "@@ -4,0 +5,2 @@\n");
    }
}
