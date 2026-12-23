//! What the installed `shared-mime-info` database says about a file's name: its types, the types
//! those are kinds of, and the ending a type is usually saved under. Names alone decide, so it
//! serves presentation (which rows a file question lists) and never authority.
//!
//! Reads what `update-mime-database` writes into every data directory's `mime` folder: `globs2`,
//! `aliases` and `subclasses`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::file_glob::{matches, tokens, Token};

/// Far above any real database; only an endless file reaches it.
const MAXIMUM_FILE: u64 = 64 * 1024 * 1024;
const PLAIN_TEXT: &str = "text/plain";
const ANY_BYTES: &str = "application/octet-stream";
/// Names other types once went by that say what those types are not: a PDF is
/// no picture and an icon no text, so `image/*` and `text/*` leave them out.
const MISLEADING_ALIASES: [&str; 2] = ["image/pdf", "text/ico"];

/// Stands in where no data directory holds a database, in the format of
/// `globs2`. Of several endings a database ranks alike, the one named first
/// here is also the one a type is saved under.
const USUAL_GLOBS: &str = "\
50:text/plain:*.txt
50:text/plain:*.log
50:text/markdown:*.md
50:text/html:*.html
50:text/html:*.htm
50:text/css:*.css
50:application/xhtml+xml:*.xhtml
50:text/csv:*.csv
50:text/x-python:*.py
50:application/json:*.json
50:application/yaml:*.yaml
50:application/xml:*.xml
50:application/pdf:*.pdf
50:application/rtf:*.rtf
50:application/epub+zip:*.epub
50:application/msword:*.doc
50:application/vnd.ms-excel:*.xls
50:application/vnd.ms-powerpoint:*.ppt
50:application/vnd.openxmlformats-officedocument.wordprocessingml.document:*.docx
50:application/vnd.openxmlformats-officedocument.spreadsheetml.sheet:*.xlsx
50:application/vnd.openxmlformats-officedocument.presentationml.presentation:*.pptx
50:application/vnd.oasis.opendocument.text:*.odt
50:application/vnd.oasis.opendocument.spreadsheet:*.ods
50:application/vnd.oasis.opendocument.presentation:*.odp
50:application/postscript:*.ps
50:image/png:*.png
50:image/jpeg:*.jpg
50:image/jpeg:*.jpeg
50:image/gif:*.gif
50:image/webp:*.webp
50:image/avif:*.avif
50:image/heif:*.heic
50:image/heif:*.heif
50:image/jxl:*.jxl
50:image/bmp:*.bmp
50:image/tiff:*.tiff
50:image/tiff:*.tif
50:image/svg+xml:*.svg
50:image/vnd.microsoft.icon:*.ico
50:audio/mpeg:*.mp3
50:audio/vnd.wave:*.wav
50:audio/flac:*.flac
50:audio/ogg:*.ogg
50:audio/ogg:*.oga
50:audio/ogg:*.opus
50:audio/x-opus+ogg:*.opus
50:audio/x-vorbis+ogg:*.ogg
50:audio/mp4:*.m4a
50:audio/aac:*.aac
50:audio/midi:*.mid
50:audio/x-matroska:*.mka
50:audio/x-aiff:*.aiff
50:video/mp4:*.mp4
50:video/mp4:*.m4v
50:video/webm:*.webm
50:video/x-matroska:*.mkv
50:video/quicktime:*.mov
50:video/mpeg:*.mpg
50:video/mpeg:*.mpeg
50:video/ogg:*.ogv
50:video/vnd.avi:*.avi
50:application/zip:*.zip
50:application/x-tar:*.tar
50:application/gzip:*.gz
50:application/zstd:*.zst
50:application/x-7z-compressed:*.7z
50:application/vnd.rar:*.rar
50:application/x-compressed-tar:*.tar.gz
50:application/x-compressed-tar:*.tgz
50:application/x-bzip2-compressed-tar:*.tar.bz2
50:application/x-xz-compressed-tar:*.tar.xz
50:application/x-zstd-compressed-tar:*.tar.zst
";
const USUAL_ALIASES: &str = "\
application/x-pdf application/pdf
application/x-zip-compressed application/zip
application/x-gzip application/gzip
application/x-yaml application/yaml
audio/mp3 audio/mpeg
audio/x-mp3 audio/mpeg
audio/x-wav audio/vnd.wave
audio/wav audio/vnd.wave
audio/x-flac audio/flac
image/jpg image/jpeg
image/svg image/svg+xml
image/x-icon image/vnd.microsoft.icon
text/json application/json
text/rtf application/rtf
text/x-markdown text/markdown
text/xml application/xml
video/x-msvideo video/vnd.avi
";
const USUAL_SUBCLASSES: &str = "\
application/json text/plain
application/rtf text/plain
application/xml text/plain
application/yaml text/plain
audio/x-opus+ogg audio/ogg
audio/x-vorbis+ogg audio/ogg
image/svg+xml application/xml
application/epub+zip application/zip
application/x-compressed-tar application/gzip
application/x-zstd-compressed-tar application/zstd
";

#[derive(Debug)]
struct Glob {
    weight: u32,
    kind: usize,
    /// How long the pattern is; of two equal weights the longer one knows
    /// more about the name.
    length: usize,
    /// The pattern as written, when its case counts.
    exact: Option<Vec<Token>>,
}

#[derive(Debug, Default)]
pub struct MimeDatabase {
    /// Every type a glob names.
    kinds: Vec<Kind>,
    /// Patterns without a wildcard, lower-cased.
    names: HashMap<String, Vec<Glob>>,
    /// `*.ending` patterns, as their lower-cased ending without its first dot.
    endings: HashMap<String, Vec<Glob>>,
    others: Vec<(Vec<Token>, Glob)>,
    aliases: HashMap<String, String>,
}

#[derive(Debug)]
struct Kind {
    name: String,
    /// The type itself, whatever it is a kind of, and every other name of
    /// any of those.
    family: Vec<String>,
    /// Its `*.ending` patterns, as written.
    endings: Vec<(u32, String)>,
}

/// What a name says.
struct Reading {
    kinds: Vec<usize>,
    /// How many bytes of the name's end named the type, its dot included.
    ending: Option<usize>,
}

impl MimeDatabase {
    /// The session's own database, read once.
    pub fn shared() -> &'static Self {
        static SHARED: OnceLock<MimeDatabase> = OnceLock::new();
        SHARED.get_or_init(|| {
            Self::read(&data_directories(
                std::env::var_os("XDG_DATA_HOME"),
                std::env::var_os("HOME"),
                std::env::var_os("XDG_DATA_DIRS"),
            ))
        })
    }

    /// Reads the `mime` folder of each data directory, the first taking
    /// precedence, or the usual types where none holds a database.
    #[must_use]
    pub fn read(directories: &[PathBuf]) -> Self {
        let mut source = Source::default();
        for directory in directories {
            let mime = directory.join("mime");
            source.globs(&text(&mime.join("globs2")));
            source.aliases(&text(&mime.join("aliases")));
            source.subclasses(&text(&mime.join("subclasses")));
        }
        if source.globs.is_empty() {
            return Self::usual();
        }
        source.database()
    }

    /// What is known without any installed database.
    fn usual() -> Self {
        let mut source = Source::default();
        source.globs(USUAL_GLOBS);
        source.aliases(USUAL_ALIASES);
        source.subclasses(USUAL_SUBCLASSES);
        source.database()
    }

    fn reading(&self, name: &[u8]) -> Reading {
        let name = String::from_utf8_lossy(name);
        let lowered = name.to_lowercase();
        let mut best = (0, 0);
        let mut found = Reading {
            kinds: Vec::new(),
            ending: None,
        };
        let mut offer = |glob: &Glob, ending: Option<usize>| {
            if glob
                .exact
                .as_ref()
                .is_some_and(|exact| !matches(exact, name.as_bytes()))
            {
                return;
            }
            let rank = (glob.weight, glob.length);
            if rank > best || found.kinds.is_empty() {
                best = rank;
                found.kinds.clear();
                found.ending = ending;
            }
            if rank == best && !found.kinds.contains(&glob.kind) {
                found.kinds.push(glob.kind);
            }
        };
        for glob in self.names.get(&lowered).into_iter().flatten() {
            offer(glob, None);
        }
        for (at, _) in lowered.match_indices('.') {
            for glob in self.endings.get(&lowered[at + 1..]).into_iter().flatten() {
                offer(glob, Some(lowered.len() - at));
            }
        }
        for (pattern, glob) in &self.others {
            if matches(pattern, lowered.as_bytes()) {
                offer(glob, None);
            }
        }
        // Lower-casing can change how long a letter is written; an ending that
        // no longer lines up with the name is not cut off it.
        found.ending = found
            .ending
            .filter(|_| lowered.len() == name.len())
            .filter(|length| name.is_char_boundary(name.len() - length));
        found
    }

    /// Whether a file called `name` is of type `pattern`, a kind of it, or
    /// one known by another name. `pattern` may cover a whole media type, as
    /// `image/*` does.
    #[must_use]
    pub fn is_a(&self, name: &[u8], pattern: &str) -> bool {
        self.reading_is_a(&self.reading(name), pattern)
    }

    /// Whether a file called `name` is of any of `patterns`, looked up once.
    pub fn is_any<'a>(&self, name: &[u8], patterns: impl Iterator<Item = &'a str>) -> bool {
        let mut patterns = patterns.peekable();
        if patterns.peek().is_none() {
            return false;
        }
        let reading = self.reading(name);
        patterns.any(|pattern| self.reading_is_a(&reading, pattern))
    }

    fn reading_is_a(&self, reading: &Reading, pattern: &str) -> bool {
        // Every file is a run of bytes.
        if pattern.eq_ignore_ascii_case(ANY_BYTES) {
            return true;
        }
        let mut family = reading
            .kinds
            .iter()
            .flat_map(|kind| &self.kinds[*kind].family);
        match pattern.strip_suffix("/*") {
            Some(media) => family.any(|kind| {
                kind.split_once('/')
                    .is_some_and(|(of, _)| of.eq_ignore_ascii_case(media))
                    && !MISLEADING_ALIASES.contains(&kind.as_str())
            }),
            None => family.any(|kind| kind.eq_ignore_ascii_case(pattern)),
        }
    }

    /// How many bytes at the end of `name` make it one of `pattern`, its dot
    /// included: seven for `backup.tar.gz`.
    #[must_use]
    pub fn ending_of(&self, name: &str, pattern: &str) -> Option<usize> {
        let reading = self.reading(name.as_bytes());
        reading
            .ending
            .filter(|_| self.reading_is_a(&reading, pattern))
    }

    /// The ending, without its first dot, that a file of type `kind` is saved
    /// under: the one its database ranks highest among those that lead back
    /// to the type. A whole media type has none.
    #[must_use]
    pub fn extension_for(&self, kind: &str) -> Option<&str> {
        let kind = kind.to_ascii_lowercase();
        let canonical = self.aliases.get(&kind).unwrap_or(&kind);
        let mut candidates = self
            .kinds
            .iter()
            .filter(|known| known.name == *canonical || known.name == kind)
            .flat_map(|known| &known.endings)
            .filter(|(_, ending)| self.is_a(format!("a.{ending}").as_bytes(), canonical))
            .collect::<Vec<_>>();
        let highest = candidates.iter().map(|(weight, _)| *weight).max()?;
        candidates.retain(|(weight, _)| *weight == highest);
        let usual = |ending: &str| {
            USUAL_GLOBS
                .lines()
                .filter_map(|line| line.rsplit_once(":*."))
                .position(|(_, known)| known == ending)
                .unwrap_or(usize::MAX)
        };
        candidates
            .into_iter()
            .map(|(_, ending)| ending.as_str())
            .min_by_key(|ending| {
                let named_after = canonical
                    .split_once('/')
                    .is_some_and(|(_, subtype)| subtype == *ending);
                (usual(ending), !named_after, ending.len(), *ending)
            })
    }
}

/// The data home first and then the system's data directories, in GLib's
/// order of preference.
fn data_directories(
    data_home: Option<OsString>,
    home: Option<OsString>,
    system: Option<OsString>,
) -> Vec<PathBuf> {
    let absolute = |value: OsString| Some(PathBuf::from(value)).filter(|path| path.is_absolute());
    let own = data_home.and_then(absolute).or_else(|| {
        home.and_then(absolute)
            .map(|home| home.join(".local/share"))
    });
    let system = system
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    own.into_iter()
        .chain(std::env::split_paths(&system).filter(|path| path.is_absolute()))
        .collect()
}

/// One file of a database; nothing when it is absent or unreadable, as a data
/// directory without a database adds nothing.
fn text(path: &Path) -> String {
    use std::io::Read;
    let mut bytes = Vec::new();
    let read =
        std::fs::File::open(path).and_then(|file| file.take(MAXIMUM_FILE).read_to_end(&mut bytes));
    if read.is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Everything the directories say, before it is put in order.
#[derive(Default)]
struct Source {
    globs: Vec<(u32, String, String, bool)>,
    aliases: HashMap<String, String>,
    parents: HashMap<String, Vec<String>>,
    /// Types whose patterns in later directories a nearer one took back.
    cleared: Vec<String>,
}

impl Source {
    fn globs(&mut self, text: &str) {
        let mut cleared = Vec::new();
        for line in text.lines().filter(|line| !line.starts_with('#')) {
            let mut parts = line.splitn(4, ':');
            let (Some(weight), Some(kind), Some(pattern)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Ok(weight) = weight.parse() else {
                continue;
            };
            if pattern.is_empty() || !kind.contains('/') {
                continue;
            }
            let kind = kind.to_ascii_lowercase();
            if pattern == "__NOGLOBS__" {
                cleared.push(kind);
                continue;
            }
            if self.cleared.contains(&kind) {
                continue;
            }
            let exact = parts
                .next()
                .is_some_and(|flags| flags.split([',', ':']).any(|flag| flag == "cs"));
            self.globs.push((weight, kind, pattern.to_owned(), exact));
        }
        self.cleared.extend(cleared);
    }

    fn aliases(&mut self, text: &str) {
        for (alias, kind) in pairs(text) {
            self.aliases.entry(alias).or_insert(kind);
        }
    }

    fn subclasses(&mut self, text: &str) {
        for (kind, parent) in pairs(text) {
            self.parents.entry(kind).or_default().push(parent);
        }
    }

    fn database(self) -> MimeDatabase {
        let mut other_names: HashMap<&str, Vec<&str>> = HashMap::new();
        for (alias, kind) in &self.aliases {
            other_names.entry(kind).or_default().push(alias);
        }
        let mut database = MimeDatabase::default();
        let mut known: HashMap<&str, usize> = HashMap::new();
        for (weight, name, pattern, exact) in &self.globs {
            let kind = *known.entry(name).or_insert_with(|| {
                database.kinds.push(Kind {
                    name: name.clone(),
                    family: self.family(name, &other_names),
                    endings: Vec::new(),
                });
                database.kinds.len() - 1
            });
            let glob = Glob {
                weight: *weight,
                kind,
                length: pattern.len(),
                exact: exact.then(|| tokens(pattern.as_bytes())),
            };
            let lowered = pattern.to_lowercase();
            let literal = |text: &str| !text.contains(['*', '?', '[', '\\']);
            if literal(&lowered) {
                database.names.entry(lowered).or_default().push(glob);
            } else if let Some(ending) = lowered.strip_prefix("*.").filter(|rest| literal(rest)) {
                let written = &pattern[2..];
                let endings = &mut database.kinds[kind].endings;
                if !endings.iter().any(|(_, known)| known == written) {
                    endings.push((*weight, written.to_owned()));
                }
                database
                    .endings
                    .entry(ending.to_owned())
                    .or_default()
                    .push(glob);
            } else {
                database.others.push((tokens(lowered.as_bytes()), glob));
            }
        }
        database.aliases = self.aliases;
        database
    }

    fn family(&self, kind: &str, other_names: &HashMap<&str, Vec<&str>>) -> Vec<String> {
        let canonical = |kind: &str| {
            self.aliases
                .get(kind)
                .map_or_else(|| kind.to_owned(), Clone::clone)
        };
        // Grows while it is walked; a type already in it is never walked
        // again, so relations going round in a circle end.
        let mut family = vec![canonical(kind)];
        let mut at = 0;
        while let Some(current) = family.get(at).cloned() {
            let implied = current.starts_with("text/").then(|| PLAIN_TEXT.to_owned());
            for parent in self
                .parents
                .get(&current)
                .into_iter()
                .flatten()
                .map(|parent| canonical(parent))
                .chain(implied)
            {
                if !family.contains(&parent) {
                    family.push(parent);
                }
            }
            at += 1;
        }
        let mut aliases = family
            .iter()
            .filter_map(|kind| other_names.get(kind.as_str()))
            .flatten()
            .map(|alias| (*alias).to_owned())
            .collect::<Vec<_>>();
        family.append(&mut aliases);
        if !family.iter().any(|known| known == kind) {
            family.push(kind.to_owned());
        }
        family
    }
}

fn pairs(text: &str) -> impl Iterator<Item = (String, String)> + '_ {
    text.lines().filter_map(|line| {
        let (first, second) = line.trim().split_once(' ')?;
        let (first, second) = (first.trim(), second.trim());
        (first.contains('/') && second.contains('/'))
            .then(|| (first.to_ascii_lowercase(), second.to_ascii_lowercase()))
    })
}

#[cfg(test)]
#[path = "mime_database_tests.rs"]
mod tests;
