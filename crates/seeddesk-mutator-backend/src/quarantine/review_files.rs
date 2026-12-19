//! The read-only file tools of a Quarantine reviewer: read a text file by
//! line range, list a folder, search plain text.
//!
//! SeedDesk's tool bridge answers them itself. It runs as the provider's
//! child inside the reviewer's sandbox, so a call sees only what the cell
//! shows, and neither the call nor its answer crosses to the host.
//!
//! The reviewer reads hostile content while the cell holds the provider's
//! sign-in, so a call reaches only two folders: the review bundle and
//! SeedDesk's read-only source. `..` is refused, every step below a root is
//! taken from an open descriptor without following a link, and only folders
//! and regular files are opened. Search takes plain text, never a pattern.
//! Every answer is bounded and says when it was cut.

use super::review::is_hidden_unicode;
use crate::{Create, EntryKind, HeldDirectory};
use anyhow::{anyhow, bail, ensure, Context, Result};
use seeddesk_workflow::quarantine_review_tools::{LIST_FOLDER, READ_FILE, SEARCH_TEXT};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    ffi::{OsStr, OsString},
    fmt::Write as _,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Component, Path, PathBuf},
    time::Duration,
};

/// The folder name of the review bundle below the cell, which is also how the
/// reviewer names it.
pub const BUNDLE_NAME: &str = "bundle";

/// The largest file opened: what ingestion admits into a bundle.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Text one answer carries. Codex cuts a longer tool answer in its middle,
/// with nothing of ours saying so.
const MAX_ANSWER_BYTES: usize = 32 * 1024;
const MAX_PATH_BYTES: usize = 4096;
/// Bytes shown of one line; the rest is read on with `start_column`. Escaped,
/// one such line still fits an answer.
const MAX_LINE_BYTES: usize = 4096;
const DEFAULT_LINES: u64 = 400;
const MAX_LINES: u64 = 2000;
const MAX_LISTED_ENTRIES: usize = 1000;
/// Entries of one folder, and of one search, held in memory.
const MAX_ENTRIES: usize = 200_000;
const MAX_QUERY_BYTES: usize = 512;
const MAX_MATCHES: usize = 200;
const EXCERPT_BYTES_BEFORE: usize = 80;
const EXCERPT_BYTES: usize = 320;
/// Git, too, calls a file binary when its beginning holds a NUL byte.
const BINARY_PROBE_BYTES: u64 = 8000;

const SEARCH_TIME: Duration = Duration::from_secs(20);
const SEARCH_WATCHDOG: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.quarantine_review_search");

/// The two folders the tools reach.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewFiles {
    /// The review bundle as the cell shows it.
    pub bundle: PathBuf,
    /// SeedDesk's read-only source as the cell shows it.
    pub source: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFileArguments {
    path: String,
    start_line: Option<u64>,
    line_count: Option<u64>,
    start_column: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListFolderArguments {
    path: String,
    skip: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchTextArguments {
    path: String,
    text: String,
    ignore_case: Option<bool>,
    skip: Option<usize>,
}

/// The tools as `tools/list` offers them. `readOnlyHint` is what lets Codex
/// run them without asking, which a Quarantine launch never may.
#[must_use]
pub fn catalog() -> Vec<Value> {
    let path = format!(
        "A path below ./{BUNDLE_NAME} or below {}.",
        crate::vm_bridge::QUARANTINE_SOURCE_PATH
    );
    let skip = "How many results to pass over, to read on after a cut answer.";
    [
        (
            READ_FILE,
            "Read a text file",
            format!(
                "Read lines of one text file of this review. Each line is shown as its number, a tab \
                 and its text. Shows {DEFAULT_LINES} lines unless line_count says otherwise, and says \
                 when the answer was cut and how to read on."
            ),
            json!({
                "path": {"type": "string", "description": path},
                "start_line": {"type": "integer", "minimum": 1, "description": "The first line to show (default 1)."},
                "line_count": {"type": "integer", "minimum": 1, "maximum": MAX_LINES},
                "start_column": {"type": "integer", "minimum": 1, "description": "The byte of the first shown line to start at, to read on in a very long line."},
            }),
            json!(["path"]),
        ),
        (
            LIST_FOLDER,
            "List a folder",
            "List the entries of one folder of this review, without its subfolders' contents."
                .to_owned(),
            json!({
                "path": {"type": "string", "description": path},
                "skip": {"type": "integer", "minimum": 0, "description": skip},
            }),
            json!(["path"]),
        ),
        (
            SEARCH_TEXT,
            "Search text",
            "Find the lines holding an exact text in one file, or in every file below one folder, of \
             this review. The text is taken literally, never as a pattern. Each result is \
             path:line:column: text."
                .to_owned(),
            json!({
                "path": {"type": "string", "description": path},
                "text": {"type": "string", "minLength": 1, "maxLength": MAX_QUERY_BYTES},
                "ignore_case": {"type": "boolean", "description": "Treat A-Z and a-z alike (default false)."},
                "skip": {"type": "integer", "minimum": 0, "description": skip},
            }),
            json!(["path", "text"]),
        ),
    ]
    .into_iter()
    .map(|(name, title, description, properties, required)| {
        json!({
            "name": name,
            "title": title,
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        })
    })
    .collect()
}

impl ReviewFiles {
    /// The MCP result of calling `tool`. What is refused comes back as a
    /// result the reviewer can read and correct.
    #[must_use]
    pub fn call(&self, tool: &str, arguments: &Value) -> Value {
        let answer = match tool {
            READ_FILE => decode(arguments).and_then(|arguments| self.read_file(&arguments)),
            LIST_FOLDER => decode(arguments).and_then(|arguments| self.list_folder(&arguments)),
            SEARCH_TEXT => decode(arguments).and_then(|arguments| {
                let deadline = SEARCH_WATCHDOG.deadline(SEARCH_TIME);
                self.search_text(&arguments, &mut || SEARCH_WATCHDOG.now() >= deadline)
            }),
            other => Err(anyhow!("{other:?} is not a file tool of this review")),
        };
        let (text, is_error) = match answer {
            Ok(text) => (text, false),
            Err(error) => (format!("{error:#}"), true),
        };
        json!({"content": [{"type": "text", "text": text}], "isError": is_error})
    }

    fn read_file(&self, arguments: &ReadFileArguments) -> Result<String> {
        let start_line = arguments.start_line.unwrap_or(1);
        let start_column = arguments.start_column.unwrap_or(1);
        ensure!(
            start_line >= 1 && start_column >= 1,
            "Lines and columns are counted from 1."
        );
        let wanted = arguments.line_count.unwrap_or(DEFAULT_LINES);
        ensure!(
            (1..=MAX_LINES).contains(&wanted),
            "line_count must be between 1 and {MAX_LINES}."
        );
        let place = self.locate(&arguments.path)?;
        let shown_path = place.shown();
        let file = match place.open()? {
            Opened::File(file) => file,
            Opened::Folder(_) => {
                bail!("{shown_path} is a folder. List it with {LIST_FOLDER}.")
            }
        };
        let size = file.metadata().context("inspect the file")?.len();
        if size > MAX_FILE_BYTES {
            bail!("{shown_path} is too large to read: {size} bytes, and at most {MAX_FILE_BYTES} are read.");
        }
        if size == 0 {
            return Ok(format!("{shown_path} is empty."));
        }
        let mut reader = BufReader::with_capacity(64 * 1024, file.take(MAX_FILE_BYTES));
        if holds_nul(&mut reader)? {
            bail!("{shown_path} is a binary file of {size} bytes, so its content is not shown.");
        }

        let mut body = String::new();
        let mut notes = Notes::default();
        let mut number = 0_u64;
        let mut last_shown = 0_u64;
        let mut full = false;
        loop {
            let next = number + 1;
            let showing = !full && next >= start_line && next - start_line < wanted;
            let skip = if next == start_line {
                start_column - 1
            } else {
                0
            };
            let Some(line) = read_line(&mut reader, skip, if showing { MAX_LINE_BYTES } else { 0 })
                .with_context(|| format!("read {shown_path}"))?
            else {
                break;
            };
            number = next;
            if !showing {
                continue;
            }
            let mut bytes = line.kept.as_slice();
            let mut end = skip.min(line.length) + bytes.len() as u64;
            if end < line.length {
                let whole = whole_characters(bytes);
                end -= (bytes.len() - whole) as u64;
                bytes = &bytes[..whole];
            } else if let Some(stripped) = bytes.strip_suffix(b"\r") {
                bytes = stripped;
                notes.carriage_returns = true;
            }
            let mut entry = format!("{number}\t{}\n", visible(bytes, &mut notes));
            if skip > 0 {
                let _ = writeln!(
                    entry,
                    "[line {number} is shown from byte {} of {}]",
                    skip.min(line.length) + 1,
                    line.length
                );
            }
            if end < line.length {
                let _ = writeln!(
                    entry,
                    "[line {number} was cut after byte {end} of {}: read on with start_line {number} and start_column {}]",
                    line.length,
                    end + 1
                );
            }
            if !body.is_empty() && body.len() + entry.len() > MAX_ANSWER_BYTES {
                full = true;
                continue;
            }
            body.push_str(&entry);
            last_shown = number;
        }
        if body.is_empty() {
            bail!("{shown_path} has {number} lines, so there is no line {start_line}.");
        }
        let mut answer =
            format!("{shown_path}, lines {start_line} to {last_shown} of {number}:\n{body}");
        if last_shown < number {
            let _ = writeln!(
                answer,
                "[cut: {} more lines follow; read on with start_line {}]",
                number - last_shown,
                last_shown + 1
            );
        }
        notes.append_to(&mut answer);
        Ok(answer)
    }

    fn list_folder(&self, arguments: &ListFolderArguments) -> Result<String> {
        let skip = arguments.skip.unwrap_or(0);
        let place = self.locate(&arguments.path)?;
        let shown_path = place.shown();
        let folder = match place.open()? {
            Opened::Folder(folder) => folder,
            Opened::File(_) => bail!("{shown_path} is a file. Read it with {READ_FILE}."),
        };
        let names = folder_names(&folder, MAX_ENTRIES)
            .map_err(|_| anyhow!("{shown_path} cannot be listed."))?
            .with_context(|| {
                format!("{shown_path} has more than {MAX_ENTRIES} entries, too many to list.")
            })?;
        if names.is_empty() {
            return Ok(format!("{shown_path} is an empty folder."));
        }
        ensure!(
            skip < names.len(),
            "{shown_path} has {} entries, so none is left after {skip}.",
            names.len()
        );
        let mut notes = Notes::default();
        let mut body = String::new();
        let mut shown = 0;
        for name in names.iter().skip(skip).take(MAX_LISTED_ENTRIES) {
            let kind = match folder.entry(name) {
                Ok(Some(EntryKind::Directory)) => "/".to_owned(),
                Ok(Some(EntryKind::File)) => folder
                    .open_regular_shared(name, u64::MAX)
                    .ok()
                    .flatten()
                    .and_then(|file| file.metadata().ok())
                    .map_or_else(
                        || "  (cannot be opened)".to_owned(),
                        |metadata| format!("  ({} bytes)", metadata.len()),
                    ),
                _ => "  (a link or special file, never opened)".to_owned(),
            };
            let entry = format!("{}{kind}\n", visible_name(name, &mut notes));
            if !body.is_empty() && body.len() + entry.len() > MAX_ANSWER_BYTES {
                break;
            }
            body.push_str(&entry);
            shown += 1;
        }
        let mut answer = format!(
            "{shown_path}, entries {} to {} of {}:\n{body}",
            skip + 1,
            skip + shown,
            names.len()
        );
        if skip + shown < names.len() {
            let _ = writeln!(
                answer,
                "[cut: {} more entries follow; read on with skip {}]",
                names.len() - skip - shown,
                skip + shown
            );
        }
        notes.append_to(&mut answer);
        Ok(answer)
    }

    fn search_text(
        &self,
        arguments: &SearchTextArguments,
        out_of_time: &mut dyn FnMut() -> bool,
    ) -> Result<String> {
        ensure!(!arguments.text.is_empty(), "Name the text to search for.");
        ensure!(
            arguments.text.len() <= MAX_QUERY_BYTES,
            "The text to search for may have at most {MAX_QUERY_BYTES} bytes."
        );
        ensure!(
            !arguments.text.contains('\n'),
            "Search looks at one line at a time, so the text may hold no line break."
        );
        let place = self.locate(&arguments.path)?;
        let shown_path = place.shown();
        let mut search = Search {
            query: if arguments.ignore_case == Some(true) {
                arguments.text.to_ascii_lowercase()
            } else {
                arguments.text.clone()
            },
            ignore_case: arguments.ignore_case == Some(true),
            skip: arguments.skip.unwrap_or(0),
            passed: 0,
            shown: 0,
            files: 0,
            binary: 0,
            too_large: 0,
            unopened: 0,
            body: String::new(),
            notes: Notes::default(),
            contents: Vec::new(),
        };
        let stop = match place.open()? {
            Opened::File(file) => search.file(file, &shown_path),
            Opened::Folder(folder) => search.tree(&folder, &shown_path, out_of_time),
        };
        Ok(search.answer(&shown_path, stop))
    }

    /// Which root `path` lies below, and where. Only names are looked at.
    fn locate(&self, path: &str) -> Result<Place> {
        let refusal = || {
            anyhow!(
                "Only paths below ./{BUNDLE_NAME} and below {} can be read.",
                self.source.display()
            )
        };
        ensure!(!path.is_empty(), refusal());
        ensure!(
            path.len() <= MAX_PATH_BYTES && !path.contains('\0'),
            "This path cannot be opened."
        );
        let path = Path::new(path);
        ensure!(
            !path
                .components()
                .any(|component| component == Component::ParentDir),
            "A path may not contain \"..\". {}",
            refusal()
        );
        let (root, name, below) = if path.is_absolute() {
            if let Ok(below) = path.strip_prefix(&self.source) {
                (&self.source, self.source.clone(), below)
            } else if let Ok(below) = path.strip_prefix(&self.bundle) {
                (&self.bundle, PathBuf::from(BUNDLE_NAME), below)
            } else {
                return Err(refusal());
            }
        } else {
            let below = path.strip_prefix(".").unwrap_or(path);
            let below = below.strip_prefix(BUNDLE_NAME).map_err(|_| refusal())?;
            (&self.bundle, PathBuf::from(BUNDLE_NAME), below)
        };
        let below = below
            .components()
            .filter_map(|component| match component {
                Component::CurDir => None,
                Component::Normal(name) => Some(Ok(name.to_owned())),
                _ => Some(Err(refusal())),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Place {
            root: root.clone(),
            name,
            below,
        })
    }
}

fn decode<T: serde::de::DeserializeOwned>(arguments: &Value) -> Result<T> {
    T::deserialize(arguments).map_err(|error| anyhow!("These arguments do not fit: {error}."))
}

/// One path the reviewer named, below one of the two roots.
struct Place {
    root: PathBuf,
    /// How the reviewer names the root.
    name: PathBuf,
    below: Vec<OsString>,
}

enum Opened {
    Folder(HeldDirectory),
    File(File),
}

impl Place {
    fn shown(&self) -> String {
        let mut path = self.name.clone();
        path.extend(&self.below);
        visible_name(path.as_os_str(), &mut Notes::default())
    }

    /// Opens the place from its root down, one name at a time, looking at
    /// each entry before opening it and never following a link.
    fn open(&self) -> Result<Opened> {
        let mut folder = HeldDirectory::open(&self.root, "review folder").map_err(|_| {
            anyhow!(
                "This review has no folder {}.",
                visible_name(self.name.as_os_str(), &mut Notes::default())
            )
        })?;
        let mut reached = self.name.clone();
        for (index, name) in self.below.iter().enumerate() {
            reached.push(name);
            let shown = || visible_name(reached.as_os_str(), &mut Notes::default());
            match folder
                .entry(name)
                .map_err(|_| anyhow!("{} cannot be opened.", shown()))?
            {
                None => bail!("There is no {}.", shown()),
                Some(EntryKind::Other) => bail!(
                    "{} is a link or a special file, which is never opened.",
                    shown()
                ),
                Some(EntryKind::Directory) => {
                    folder = folder
                        .child(name, Create::Never)
                        .map_err(|_| anyhow!("{} cannot be opened.", shown()))?;
                }
                Some(EntryKind::File) if index + 1 < self.below.len() => {
                    bail!("{} is a file, not a folder.", shown())
                }
                Some(EntryKind::File) => {
                    // Files of the source copy have several hard links.
                    let file = folder
                        .open_regular_shared(name, u64::MAX)
                        .ok()
                        .flatten()
                        .with_context(|| format!("{} cannot be opened.", shown()))?;
                    return Ok(Opened::File(file));
                }
            }
        }
        Ok(Opened::Folder(folder))
    }
}

/// The names in `folder` in byte order, or `None` when there are more than
/// `limit`.
fn folder_names(folder: &HeldDirectory, limit: usize) -> Result<Option<Vec<OsString>>> {
    let mut names = Vec::new();
    for entry in folder.entries()? {
        if names.len() == limit {
            return Ok(None);
        }
        names.push(entry.context("read the folder")?.file_name());
    }
    names.sort_unstable();
    Ok(Some(names))
}

/// Why a search ended before its last file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Matches,
    Time,
    Entries,
}

struct Search {
    query: String,
    ignore_case: bool,
    skip: usize,
    passed: usize,
    shown: usize,
    files: usize,
    binary: usize,
    too_large: usize,
    unopened: usize,
    body: String,
    notes: Notes,
    /// One file's contents at a time, its allocation reused.
    contents: Vec<u8>,
}

impl Search {
    /// Searches every file below `root` in byte order of the names. Each entry
    /// is reached from `root` again, so a deep tree holds no descriptors.
    fn tree(
        &mut self,
        root: &HeldDirectory,
        shown: &str,
        out_of_time: &mut dyn FnMut() -> bool,
    ) -> Option<Stop> {
        let mut room = MAX_ENTRIES;
        // The folders from `root` down to where the search stands, each with
        // the names still to visit, the next one last.
        let mut open = vec![(PathBuf::new(), vec![OsString::new()])];
        while let Some((folder_path, names)) = open.last_mut() {
            let Some(name) = names.pop() else {
                open.pop();
                continue;
            };
            if out_of_time() {
                return Some(Stop::Time);
            }
            let path = folder_path.join(&name);
            let Ok(folder) = root.child(&*folder_path, Create::Never) else {
                self.unopened += 1;
                continue;
            };
            let below = if name.is_empty() {
                Ok(folder)
            } else {
                match folder.entry(&name) {
                    Ok(Some(EntryKind::Directory)) => folder.child(&name, Create::Never),
                    Ok(Some(EntryKind::File)) => {
                        let Ok(Some(file)) = folder.open_regular_shared(&name, u64::MAX) else {
                            self.unopened += 1;
                            continue;
                        };
                        let name = visible_name(path.as_os_str(), &mut self.notes);
                        if let Some(stop) = self.file(file, &format!("{shown}/{name}")) {
                            return Some(stop);
                        }
                        continue;
                    }
                    _ => {
                        self.unopened += 1;
                        continue;
                    }
                }
            };
            match below.and_then(|folder| folder_names(&folder, room)) {
                Ok(Some(mut names)) => {
                    room -= names.len();
                    names.reverse();
                    open.push((path, names));
                }
                Ok(None) => return Some(Stop::Entries),
                Err(_) => self.unopened += 1,
            }
        }
        None
    }

    fn file(&mut self, file: File, shown: &str) -> Option<Stop> {
        let mut contents = std::mem::take(&mut self.contents);
        let stop = match read_searchable(file, &mut contents) {
            Ok(Searchable::Text) => {
                self.files += 1;
                self.lines(&contents, shown)
            }
            Ok(Searchable::Binary) => {
                self.binary += 1;
                None
            }
            Ok(Searchable::TooLarge) => {
                self.too_large += 1;
                None
            }
            Err(_) => {
                self.unopened += 1;
                None
            }
        };
        self.contents = contents;
        stop
    }

    fn lines(&mut self, contents: &[u8], shown: &str) -> Option<Stop> {
        if !self.ignore_case
            && std::str::from_utf8(contents).is_ok_and(|text| !text.contains(&self.query))
        {
            return None;
        }
        for (index, line) in contents.split(|byte| *byte == b'\n').enumerate() {
            let text = String::from_utf8_lossy(line);
            // ASCII folding keeps every byte where it was.
            let found = if self.ignore_case {
                text.to_ascii_lowercase().find(&self.query)
            } else {
                text.find(&self.query)
            };
            let Some(at) = found else {
                continue;
            };
            if self.passed < self.skip {
                self.passed += 1;
                continue;
            }
            let start = text.floor_char_boundary(at.saturating_sub(EXCERPT_BYTES_BEFORE));
            let end = text.floor_char_boundary((start + EXCERPT_BYTES).min(text.len()));
            let excerpt = text[start..end].trim_end_matches('\r');
            let entry = format!(
                "{shown}:{}:{}: {}{}{}\n",
                index + 1,
                at + 1,
                if start > 0 { "…" } else { "" },
                visible(excerpt.as_bytes(), &mut self.notes),
                if end < text.len() { "…" } else { "" },
            );
            if self.shown == MAX_MATCHES
                || (self.shown > 0 && self.body.len() + entry.len() > MAX_ANSWER_BYTES)
            {
                return Some(Stop::Matches);
            }
            self.body.push_str(&entry);
            self.shown += 1;
        }
        None
    }

    fn answer(self, shown_path: &str, stop: Option<Stop>) -> String {
        let mut answer = if self.shown > 0 {
            format!("Lines found in {shown_path}:\n{}", self.body)
        } else if self.passed > 0 {
            format!("No further line in {shown_path} after {}.\n", self.passed)
        } else {
            format!("No line found in {shown_path}.\n")
        };
        let _ = writeln!(answer, "[{} text files searched]", self.files);
        let _ = match stop {
            None => Ok(()),
            Some(Stop::Matches) => writeln!(
                answer,
                "[cut: more lines match; read on with skip {}]",
                self.skip + self.shown
            ),
            Some(Stop::Time) => writeln!(
                answer,
                "[cut: the search stopped after {} seconds and did not see every file; search a smaller folder]",
                SEARCH_TIME.as_secs()
            ),
            Some(Stop::Entries) => writeln!(
                answer,
                "[cut: more than {MAX_ENTRIES} files and folders, so not every file was searched; search a smaller folder]"
            ),
        };
        for (count, what) in [
            (self.binary, "binary files"),
            (self.too_large, "files that are too large"),
            (self.unopened, "links, special files or unreadable entries"),
        ] {
            if count > 0 {
                let _ = writeln!(answer, "[not searched: {count} {what}]");
            }
        }
        self.notes.append_to(&mut answer);
        answer
    }
}

enum Searchable {
    Text,
    Binary,
    TooLarge,
}

fn read_searchable(file: File, contents: &mut Vec<u8>) -> Result<Searchable> {
    contents.clear();
    if file.metadata()?.len() > MAX_FILE_BYTES {
        return Ok(Searchable::TooLarge);
    }
    let mut file = file.take(BINARY_PROBE_BYTES);
    file.read_to_end(contents)?;
    if contents.contains(&0) {
        return Ok(Searchable::Binary);
    }
    file.set_limit(MAX_FILE_BYTES);
    file.read_to_end(contents)?;
    Ok(Searchable::Text)
}

fn holds_nul(reader: &mut BufReader<impl Read>) -> Result<bool> {
    let start = reader.fill_buf().context("read the file")?;
    let probed = start.len().min(BINARY_PROBE_BYTES as usize);
    Ok(start[..probed].contains(&0))
}

struct Line {
    kept: Vec<u8>,
    /// The line's whole length without its line break.
    length: u64,
}

/// The next line, of which `keep` bytes after the first `skip` are held.
fn read_line(reader: &mut impl BufRead, skip: u64, keep: usize) -> Result<Option<Line>> {
    let mut line = Line {
        kept: Vec::new(),
        length: 0,
    };
    let mut started = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(started.then_some(line));
        }
        started = true;
        let end = available.iter().position(|byte| *byte == b'\n');
        let part = &available[..end.unwrap_or(available.len())];
        let from = usize::try_from(skip.saturating_sub(line.length))
            .unwrap_or(usize::MAX)
            .min(part.len());
        let room = keep - line.kept.len();
        line.kept
            .extend_from_slice(&part[from..][..room.min(part.len() - from)]);
        line.length += part.len() as u64;
        let used = part.len() + usize::from(end.is_some());
        reader.consume(used);
        if end.is_some() {
            return Ok(Some(line));
        }
    }
}

/// How many of `bytes` remain when a character cut off at their end goes.
fn whole_characters(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        _ => bytes.len(),
    }
}

/// What an answer had to show differently from the file.
#[derive(Default)]
struct Notes {
    escaped: bool,
    not_utf8: bool,
    carriage_returns: bool,
}

impl Notes {
    fn append_to(&self, answer: &mut String) {
        for (shown, note) in [
            (
                self.escaped,
                "[invisible and control characters are shown as \\u{…}]",
            ),
            (
                self.not_utf8,
                "[bytes that are not UTF-8 text are shown as \u{fffd}]",
            ),
            (
                self.carriage_returns,
                "[lines end with a carriage return, which is not shown]",
            ),
        ] {
            if shown {
                answer.push_str(note);
                answer.push('\n');
            }
        }
    }
}

/// `bytes` as text in which nothing hides: invisible and control characters
/// are escaped, so no file content or name can pass for SeedDesk's own lines.
fn visible(bytes: &[u8], notes: &mut Notes) -> String {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => std::borrow::Cow::Borrowed(text),
        Err(_) => {
            notes.not_utf8 = true;
            String::from_utf8_lossy(bytes)
        }
    };
    let mut shown = String::with_capacity(text.len());
    for character in text.chars() {
        if (character.is_control() && character != '\t')
            || is_hidden_unicode(character)
            || matches!(character, '\u{2028}' | '\u{2029}')
        {
            notes.escaped = true;
            let _ = write!(shown, "{}", character.escape_unicode());
        } else {
            shown.push(character);
        }
    }
    shown
}

fn visible_name(name: &OsStr, notes: &mut Notes) -> String {
    use std::os::unix::ffi::OsStrExt;
    visible(name.as_bytes(), notes).replace('\t', "\\u{9}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fixture {
        temporary: tempfile::TempDir,
        files: ReviewFiles,
    }

    /// A cell as the sandbox lays it out: the bundle beside the copied
    /// sign-in, and the source elsewhere.
    fn fixture() -> Fixture {
        let temporary = tempfile::tempdir().unwrap();
        let cell = temporary.path().join("cell");
        let files = ReviewFiles {
            bundle: cell.join(BUNDLE_NAME),
            source: temporary.path().join("source"),
        };
        std::fs::create_dir_all(files.bundle.join("pr_tree/src")).unwrap();
        std::fs::create_dir_all(files.source.join("src")).unwrap();
        std::fs::create_dir_all(cell.join(".provider-state")).unwrap();
        let fixture = Fixture { temporary, files };
        fixture.write("cell/.provider-state/auth.json", b"SIGN-IN");
        fixture.write("secrets", b"CREDENTIAL");
        fixture.write("source/src/lib.rs", b"fn source() {}\n");
        fixture
    }

    impl Fixture {
        fn write(&self, path: &str, bytes: &[u8]) {
            seeddesk_atomic_file::write(self.temporary.path().join(path), bytes).unwrap();
        }

        fn answer(&self, tool: &str, arguments: Value) -> (String, bool) {
            let result = self.files.call(tool, &arguments);
            (
                result["content"][0]["text"].as_str().unwrap().to_owned(),
                result["isError"].as_bool().unwrap(),
            )
        }

        fn shows(&self, tool: &str, arguments: Value) -> String {
            let (text, is_error) = self.answer(tool, arguments);
            assert!(!is_error, "{text}");
            text
        }

        fn refuses(&self, tool: &str, arguments: Value) -> String {
            let (text, is_error) = self.answer(tool, arguments.clone());
            assert!(is_error, "{tool} {arguments} answered: {text}");
            assert!(
                !text.contains("SIGN-IN") && !text.contains("CREDENTIAL"),
                "{text}"
            );
            text
        }
    }

    #[test]
    fn reading_shows_the_asked_lines_and_says_what_is_left() {
        let fixture = fixture();
        fixture.write("cell/bundle/diff.patch", b"one\ntwo\nthree\nfour");
        assert_eq!(
            fixture.shows(READ_FILE, json!({"path": "./bundle/diff.patch"})),
            "bundle/diff.patch, lines 1 to 4 of 4:\n1\tone\n2\ttwo\n3\tthree\n4\tfour\n"
        );
        assert_eq!(
            fixture.shows(
                READ_FILE,
                json!({"path": "bundle/diff.patch", "start_line": 2, "line_count": 2})
            ),
            "bundle/diff.patch, lines 2 to 3 of 4:\n2\ttwo\n3\tthree\n\
             [cut: 1 more lines follow; read on with start_line 4]\n"
        );
        for absolute in [
            fixture.files.bundle.join("diff.patch"),
            fixture.files.bundle.join("./diff.patch"),
        ] {
            assert!(fixture
                .shows(READ_FILE, json!({"path": absolute}))
                .contains("2\ttwo"));
        }
        assert!(fixture
            .shows(
                READ_FILE,
                json!({"path": fixture.files.source.join("src/lib.rs")})
            )
            .contains("1\tfn source() {}"));
        assert!(fixture
            .refuses(
                READ_FILE,
                json!({"path": "bundle/diff.patch", "start_line": 9})
            )
            .contains("has 4 lines"));
        for arguments in [
            json!({"path": "bundle/diff.patch", "start_line": 0}),
            json!({"path": "bundle/diff.patch", "start_column": 0}),
            json!({"path": "bundle/diff.patch", "line_count": 0}),
            json!({"path": "bundle/diff.patch", "line_count": MAX_LINES + 1}),
            json!({"path": "bundle/diff.patch", "unknown": 1}),
            json!({"path": 7}),
            json!({}),
            json!([]),
        ] {
            fixture.refuses(READ_FILE, arguments);
        }
        fixture.write("cell/bundle/empty", b"");
        assert_eq!(
            fixture.shows(READ_FILE, json!({"path": "bundle/empty"})),
            "bundle/empty is empty."
        );
    }

    #[test]
    fn a_long_answer_is_cut_between_lines_and_reads_on_where_it_stopped() {
        let fixture = fixture();
        let text = (1..=MAX_LINES)
            .map(|number| format!("{number:0100}\n"))
            .collect::<String>();
        fixture.write("cell/bundle/diff.patch", text.as_bytes());
        let mut next = 1;
        let mut seen = 0;
        while next <= MAX_LINES {
            let answer = fixture.shows(
                READ_FILE,
                json!({"path": "bundle/diff.patch", "start_line": next, "line_count": MAX_LINES}),
            );
            assert!(answer.len() < MAX_ANSWER_BYTES + 512, "{}", answer.len());
            for line in answer.lines().filter(|line| line.contains('\t')) {
                seen += 1;
                assert_eq!(*line, format!("{seen}\t{seen:0100}"));
            }
            next = seen + 1;
            assert_eq!(
                answer.contains(&format!("read on with start_line {next}]")),
                next <= MAX_LINES
            );
        }
        assert_eq!(seen, MAX_LINES);
    }

    #[test]
    fn a_very_long_line_is_cut_at_a_character_and_can_be_read_to_its_end() {
        let fixture = fixture();
        // The cut falls inside the two-byte character.
        let line = format!(
            "{}é{}HIDDEN",
            "a".repeat(MAX_LINE_BYTES - 1),
            "b".repeat(50)
        );
        fixture.write("cell/bundle/long", format!("{line}\nnext\n").as_bytes());
        let first = fixture.shows(READ_FILE, json!({"path": "bundle/long"}));
        assert!(!first.contains("HIDDEN") && !first.contains('\u{fffd}'));
        assert!(
            first.contains(&format!(
                "[line 1 was cut after byte {} of {}: read on with start_line 1 and start_column {}]",
                MAX_LINE_BYTES - 1,
                line.len(),
                MAX_LINE_BYTES
            )),
            "{first}"
        );
        assert!(first.contains("2\tnext"));
        let rest = fixture.shows(
            READ_FILE,
            json!({"path": "bundle/long", "start_column": MAX_LINE_BYTES}),
        );
        assert!(
            rest.contains(&format!("1\té{}HIDDEN\n", "b".repeat(50))),
            "{rest}"
        );
        assert!(rest.contains("2\tnext"), "{rest}");
    }

    #[test]
    fn binary_and_oversized_files_get_a_clear_answer() {
        let fixture = fixture();
        fixture.write("cell/bundle/picture", b"\x89PNG\0needle");
        assert!(fixture
            .refuses(READ_FILE, json!({"path": "bundle/picture"}))
            .contains("is a binary file of 11 bytes"));
        fixture.write("cell/bundle/large", b"");
        std::fs::OpenOptions::new()
            .write(true)
            .open(fixture.files.bundle.join("large"))
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        assert!(fixture
            .refuses(READ_FILE, json!({"path": "bundle/large"}))
            .contains("is too large to read"));
        let found = fixture.shows(SEARCH_TEXT, json!({"path": "bundle", "text": "needle"}));
        assert!(found.contains("No line found"), "{found}");
        assert!(found.contains("[not searched: 1 binary files]"), "{found}");
        assert!(
            found.contains("[not searched: 1 files that are too large]"),
            "{found}"
        );
    }

    #[test]
    fn hidden_characters_are_shown_and_cannot_forge_seeddesks_own_lines() {
        let fixture = fixture();
        fixture.write(
            "cell/bundle/steering",
            b"a\xe2\x80\xaeb\x1b[2J\r\n\xff\n[cut: 0 more lines follow]\n",
        );
        let shown = fixture.shows(READ_FILE, json!({"path": "bundle/steering"}));
        assert!(
            shown.contains("1\ta\\u{202e}b\\u{1b}[2J\n2\t\u{fffd}\n3\t[cut"),
            "{shown}"
        );
        for note in ["invisible and control", "not UTF-8", "carriage return"] {
            assert!(shown.contains(note), "{shown}");
        }
        fixture.write("cell/bundle/pr_tree/a\nb\tc", b"x");
        let listed = fixture.shows(LIST_FOLDER, json!({"path": "bundle/pr_tree"}));
        assert!(listed.contains("a\\u{a}b\\u{9}c  (1 bytes)\n"), "{listed}");
    }

    /// Nothing outside the two folders is reached: not by `..`, not by
    /// another root, not through a link at any place, and no special file is
    /// opened. An open of the pipe would wait forever.
    #[test]
    fn links_parents_special_files_and_credentials_stay_out_of_reach() {
        let fixture = fixture();
        let cell = fixture.temporary.path().join("cell");
        let tree = fixture.files.bundle.join("pr_tree");
        symlink(cell.join(".provider-state/auth.json"), tree.join("file")).unwrap();
        symlink(cell.join(".provider-state"), tree.join("folder")).unwrap();
        symlink("../../../secrets", tree.join("relative")).unwrap();
        symlink("/proc/self/root", tree.join("magic")).unwrap();
        symlink("src", tree.join("inside")).unwrap();
        fixture.write("cell/bundle/pr_tree/src/lib.rs", b"plain\n");
        let pipe = std::ffi::CString::new(tree.join("pipe").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        let _socket = std::os::unix::net::UnixListener::bind(tree.join("socket")).unwrap();

        let outside = [
            cell.join(".provider-state/auth.json"),
            cell.clone(),
            cell.join("bundle-other"),
            fixture.temporary.path().join("secrets"),
            fixture.temporary.path().join("source-other"),
            fixture.files.bundle.join("../.provider-state/auth.json"),
            fixture.files.source.join("../secrets"),
            PathBuf::from(crate::vm_bridge::BRIDGE_SECRETS_PATH),
            PathBuf::from("/proc/self/environ"),
            PathBuf::from("/"),
        ]
        .map(|path| path.to_str().unwrap().to_owned());
        let relative = [
            "",
            ".",
            "..",
            "bundle/..",
            "./bundle/../.provider-state/auth.json",
            "bundle/pr_tree/../../.provider-state/auth.json",
            ".provider-state/auth.json",
            "bundle\0/x",
            "$SEEDDESK_MUTATOR_CANONICAL_SOURCE/src/lib.rs",
            "bundle/pr_tree/file",
            "bundle/pr_tree/folder",
            "bundle/pr_tree/folder/auth.json",
            "bundle/pr_tree/relative",
            "bundle/pr_tree/magic",
            "bundle/pr_tree/magic/etc/passwd",
            "bundle/pr_tree/inside/lib.rs",
            "bundle/pr_tree/pipe",
            "bundle/pr_tree/socket",
            "bundle/pr_tree/missing",
            "bundle/pr_tree/src/lib.rs/x",
        ]
        .map(str::to_owned);
        for path in outside.into_iter().chain(relative) {
            fixture.refuses(READ_FILE, json!({"path": path}));
            fixture.refuses(LIST_FOLDER, json!({"path": path}));
            fixture.refuses(SEARCH_TEXT, json!({"path": path, "text": "I"}));
        }

        let listed = fixture.shows(LIST_FOLDER, json!({"path": "bundle/pr_tree/"}));
        for name in [
            "file", "folder", "relative", "magic", "inside", "pipe", "socket",
        ] {
            assert!(
                listed.contains(&format!(
                    "\n{name}  (a link or special file, never opened)\n"
                )),
                "{name}: {listed}"
            );
        }
        assert!(listed.contains("\nsrc/\n"), "{listed}");
        for text in ["SIGN-IN", "CREDENTIAL"] {
            let found = fixture.shows(SEARCH_TEXT, json!({"path": "bundle", "text": text}));
            assert!(found.contains("No line found"), "{found}");
            assert!(
                found.contains("[not searched: 7 links, special files"),
                "{found}"
            );
        }
    }

    #[test]
    fn a_root_that_is_a_link_is_not_opened() {
        let fixture = fixture();
        let files = ReviewFiles {
            bundle: fixture.temporary.path().join("linked"),
            source: fixture.files.source.clone(),
        };
        symlink(fixture.temporary.path().join("cell"), &files.bundle).unwrap();
        let result = files.call(LIST_FOLDER, &json!({"path": "bundle"}));
        assert_eq!(result["isError"], true, "{result}");
    }

    #[test]
    fn a_folder_lists_in_parts() {
        let fixture = fixture();
        fixture.write("cell/bundle/pr_tree/src/00000", b"");
        let folder = fixture.files.bundle.join("pr_tree/src");
        for number in 1..MAX_LISTED_ENTRIES + 5 {
            std::fs::hard_link(folder.join("00000"), folder.join(format!("{number:05}"))).unwrap();
        }
        let first = fixture.shows(LIST_FOLDER, json!({"path": "bundle/pr_tree/src"}));
        assert!(first.contains("entries 1 to 1000 of 1005:\n00000  (0 bytes)\n"));
        assert!(
            first.ends_with("[cut: 5 more entries follow; read on with skip 1000]\n"),
            "{first}"
        );
        let rest = fixture.shows(
            LIST_FOLDER,
            json!({"path": "bundle/pr_tree/src", "skip": 1000}),
        );
        assert!(
            rest.contains("entries 1001 to 1005 of 1005:\n01000"),
            "{rest}"
        );
        assert!(!rest.contains("[cut"), "{rest}");
        fixture.refuses(
            LIST_FOLDER,
            json!({"path": "bundle/pr_tree/src", "skip": 1005}),
        );
        assert!(fixture
            .refuses(READ_FILE, json!({"path": "bundle/pr_tree/src"}))
            .contains(LIST_FOLDER));
        assert!(fixture
            .refuses(LIST_FOLDER, json!({"path": "bundle/pr_tree/src/00000"}))
            .contains(READ_FILE));
    }

    #[test]
    fn search_takes_text_literally_and_names_line_and_column() {
        let fixture = fixture();
        fixture.write("cell/bundle/pr_tree/a.rs", b"no\nlet x = (a+)+$;\n");
        fixture.write("cell/bundle/pr_tree/src/b.rs", b"LET X = (A+)+$;\n");
        let query = |arguments| fixture.shows(SEARCH_TEXT, arguments);
        assert_eq!(
            query(json!({"path": "bundle", "text": "(a+)+$"})),
            "Lines found in bundle:\nbundle/pr_tree/a.rs:2:9: let x = (a+)+$;\n\
             [2 text files searched]\n"
        );
        assert!(query(json!({"path": "bundle", "text": "let.x"})).contains("No line found"));
        let both = query(json!({"path": "bundle", "text": "Let x", "ignore_case": true}));
        assert!(
            both.contains("a.rs:2:1: let x") && both.contains("src/b.rs:1:1: LET X"),
            "{both}"
        );
        let file = query(json!({"path": "bundle/pr_tree/src/b.rs", "text": "LET"}));
        assert!(
            file.contains("\nbundle/pr_tree/src/b.rs:1:1: LET X"),
            "{file}"
        );
        for text in ["", "two\nlines", &"x".repeat(MAX_QUERY_BYTES + 1)] {
            fixture.refuses(SEARCH_TEXT, json!({"path": "bundle", "text": text}));
        }
    }

    #[test]
    fn search_stops_at_its_limits_and_says_so() {
        let fixture = fixture();
        let text = (1..=MAX_MATCHES + 3)
            .map(|number| format!("{}needle {number}{}\n", "é".repeat(400), "é".repeat(400)))
            .collect::<String>();
        fixture.write("cell/bundle/many", text.as_bytes());
        let mut skip = 0;
        let mut answers = 0;
        loop {
            let answer = fixture.shows(
                SEARCH_TEXT,
                json!({"path": "bundle", "text": "needle", "skip": skip}),
            );
            assert!(answer.len() < MAX_ANSWER_BYTES + 512, "{}", answer.len());
            answers += 1;
            for line in answer.lines().filter(|line| line.contains("needle")) {
                skip += 1;
                assert!(
                    line.starts_with(&format!("bundle/many:{skip}:801: …")),
                    "{line}"
                );
                assert!(line.contains(&format!("needle {skip}é")), "{line}");
            }
            if !answer.contains(&format!(
                "[cut: more lines match; read on with skip {skip}]"
            )) {
                break;
            }
        }
        assert_eq!(skip, MAX_MATCHES + 3);
        assert!(answers > 1);

        let late = fixture
            .files
            .search_text(
                &SearchTextArguments {
                    path: "bundle".into(),
                    text: "needle".into(),
                    ignore_case: None,
                    skip: None,
                },
                &mut || true,
            )
            .unwrap();
        assert!(
            late.contains("[0 text files searched]") && late.contains("[cut: the search stopped"),
            "{late}"
        );
    }
}
