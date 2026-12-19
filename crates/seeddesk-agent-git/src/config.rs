//! Reading a Git configuration file the way Git reads it, for the two facts
//! SeedDesk needs before it runs Git: whether the repository switches on
//! per-worktree configuration, and which files the configuration includes.

use crate::{files, Error, Result};
use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

/// One `section.key = value` line. Section and key are lower case, as Git
/// compares them; a subsection keeps its case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub section: String,
    pub subsection: Option<String>,
    pub key: String,
    /// `None` for a key written without `=`, which Git reads as true.
    pub value: Option<String>,
}

/// Parse the text of one configuration file, includes not followed.
pub(crate) fn parse(text: &[u8], shown: &Path) -> Result<Vec<Entry>> {
    let text = std::str::from_utf8(text).map_err(|_| {
        Error::new(format!(
            "the Git configuration {} is not UTF-8",
            shown.display()
        ))
    })?;
    let bad = |line: usize| {
        Error::new(format!(
            "the Git configuration {} has a line SeedDesk cannot read (line {line})",
            shown.display()
        ))
    };
    let mut entries = Vec::new();
    let mut section: Option<(String, Option<String>)> = None;
    let mut lines = text.split('\n').enumerate().peekable();
    while let Some((index, line)) = lines.next() {
        let mut line = line.trim_start().to_owned();
        while line.ends_with('\\') && !line.ends_with("\\\\") {
            line.pop();
            match lines.next() {
                Some((_, next)) => line.push_str(next),
                None => break,
            }
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        let rest = if let Some(header) = trimmed.strip_prefix('[') {
            let close = header.find(']').ok_or_else(|| bad(index + 1))?;
            section = Some(parse_header(&header[..close]).ok_or_else(|| bad(index + 1))?);
            header[close + 1..].trim()
        } else {
            trimmed
        };
        if rest.is_empty() || rest.starts_with('#') || rest.starts_with(';') {
            continue;
        }
        let (name, value) = match rest.find('=') {
            Some(at) => (rest[..at].trim(), Some(parse_value(&rest[at + 1..]))),
            None => {
                let name = rest.split(['#', ';']).next().unwrap_or_default().trim();
                (name, None)
            }
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(bad(index + 1));
        }
        let (section_name, subsection) = section.clone().ok_or_else(|| bad(index + 1))?;
        entries.push(Entry {
            section: section_name,
            subsection,
            key: name.to_ascii_lowercase(),
            value,
        });
    }
    Ok(entries)
}

/// `section`, `section "subsection"` or the older `section.subsection`.
fn parse_header(header: &str) -> Option<(String, Option<String>)> {
    let header = header.trim();
    if let Some(quote) = header.find('"') {
        let name = header[..quote].trim();
        let quoted = header[quote + 1..].strip_suffix('"')?;
        let mut subsection = String::new();
        let mut characters = quoted.chars();
        while let Some(c) = characters.next() {
            match c {
                '\\' => subsection.push(characters.next()?),
                c => subsection.push(c),
            }
        }
        return Some((name.to_ascii_lowercase(), Some(subsection)));
    }
    match header.split_once('.') {
        Some((name, subsection)) => Some((
            name.to_ascii_lowercase(),
            Some(subsection.to_ascii_lowercase()),
        )),
        None => Some((header.to_ascii_lowercase(), None)),
    }
}

/// A value as Git reads it: quotes removed, escapes taken, a comment outside
/// quotes cut off, and space at either end dropped unless quoted.
fn parse_value(raw: &str) -> String {
    let mut value = String::new();
    let mut quoted = false;
    // Space is kept only once something follows it.
    let mut pending_space = String::new();
    let mut characters = raw.chars();
    while let Some(c) = characters.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => {
                let escaped = match characters.next() {
                    Some('n') => '\n',
                    Some('t') => '\t',
                    Some('b') => '\u{8}',
                    Some(other) => other,
                    None => break,
                };
                value.push_str(&pending_space);
                pending_space.clear();
                value.push(escaped);
            }
            '#' | ';' if !quoted => break,
            c if c.is_whitespace() && !quoted => {
                if !value.is_empty() {
                    pending_space.push(c);
                }
            }
            c => {
                value.push_str(&pending_space);
                pending_space.clear();
                value.push(c);
            }
        }
    }
    value
}

/// Git's reading of a boolean: a key without a value, `true`, `yes`, `on` or
/// a number other than zero.
fn is_true(value: &Option<String>) -> bool {
    match value {
        None => true,
        Some(value) => {
            let value = value.trim().to_ascii_lowercase();
            matches!(value.as_str(), "true" | "yes" | "on")
                || value.parse::<i64>().is_ok_and(|number| number != 0)
        }
    }
}

/// Whether these entries switch on `extensions.worktreeConfig`. The last
/// setting wins, as Git reads it.
pub(crate) fn worktree_config_enabled(entries: &[Entry]) -> bool {
    entries
        .iter()
        .rev()
        .find(|entry| {
            entry.section == "extensions"
                && entry.subsection.is_none()
                && entry.key == "worktreeconfig"
        })
        .is_some_and(|entry| is_true(&entry.value))
}

/// The paths these entries include (`include.path` and
/// `includeIf.<condition>.path`, whatever the condition), resolved as Git
/// resolves them against `file`, the file that holds them.
fn included_paths(entries: &[Entry], file: &Path) -> Vec<PathBuf> {
    entries
        .iter()
        .filter(|entry| {
            entry.key == "path"
                && ((entry.section == "include" && entry.subsection.is_none())
                    || (entry.section == "includeif" && entry.subsection.is_some()))
        })
        .filter_map(|entry| entry.value.as_deref())
        .filter(|value| !value.is_empty())
        .filter_map(|value| {
            if let Some(below_home) = value.strip_prefix("~/") {
                let home = std::env::var_os("HOME")?;
                Some(Path::new(&home).join(below_home))
            } else if Path::new(value).is_absolute() {
                Some(PathBuf::from(value))
            } else {
                Some(file.parent()?.join(value))
            }
        })
        .collect()
}

/// Git follows includes at most this deep (`MAX_INCLUDE_DEPTH`).
const MAX_INCLUDE_DEPTH: usize = 10;

/// Every file `config`, whose entries are `entries`, includes, followed into
/// each included file in turn. A file that does not exist is left out, as
/// Git skips it.
pub(crate) fn included_files(entries: &[Entry], config: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = included_paths(entries, config)
        .into_iter()
        .map(|path| (path, 1))
        .collect::<Vec<_>>();
    while let Some((path, depth)) = pending.pop() {
        if depth > MAX_INCLUDE_DEPTH || found.contains(&path) {
            continue;
        }
        let text = match std::fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() && metadata.len() <= files::MAX_CONFIG_BYTES => {
                std::fs::read(&path).map_err(|error| {
                    Error::io(
                        format!("read the included Git configuration {}", path.display()),
                        error,
                    )
                })?
            }
            Ok(_) => {
                return Err(Error::new(format!(
                    "the included Git configuration {} is not a regular file of at most {} bytes",
                    path.display(),
                    files::MAX_CONFIG_BYTES
                )))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(Error::io(
                    format!("inspect the included Git configuration {}", path.display()),
                    error,
                ))
            }
        };
        let nested = parse(&text, &path)?;
        pending.extend(
            included_paths(&nested, &path)
                .into_iter()
                .map(|included| (included, depth + 1)),
        );
        found.push(path);
    }
    Ok(found)
}

pub(crate) fn name(name: &str) -> &OsStr {
    OsStr::from_bytes(name.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(text: &str) -> Vec<Entry> {
        parse(text.as_bytes(), Path::new("/repository/config")).unwrap()
    }

    #[test]
    fn worktree_config_is_read_as_git_reads_a_boolean() {
        assert!(!worktree_config_enabled(&entries(
            "[core]\n\trepositoryformatversion = 1\n"
        )));
        assert!(worktree_config_enabled(&entries(
            "[extensions]\n\tworktreeConfig = true\n"
        )));
        assert!(worktree_config_enabled(&entries(
            "[Extensions]\nWorktreeConfig\n"
        )));
        assert!(worktree_config_enabled(&entries(
            "[extensions]\nworktreeconfig = 1 # set by sparse-checkout\n"
        )));
        assert!(!worktree_config_enabled(&entries(
            "[extensions]\nworktreeConfig = true\nworktreeConfig = false\n"
        )));
        assert!(!worktree_config_enabled(&entries(
            "[extensions \"other\"]\nworktreeConfig = true\n"
        )));
        assert!(worktree_config_enabled(&entries(
            "[extensions] worktreeConfig = \"yes\"\n"
        )));
    }

    #[test]
    fn includes_are_found_for_every_condition_and_resolved_against_their_file() {
        let found = included_paths(
            &entries(
                "[include]\n\tpath = shared.inc\n[includeIf \"gitdir:/x/\"]\n\tpath = /abs/one\n\
                 [includeIf \"onbranch:main\"]\n\tpath = \"two words\"\n[other]\n\tpath = no\n",
            ),
            Path::new("/repository/config"),
        );
        assert_eq!(
            found,
            vec![
                PathBuf::from("/repository/shared.inc"),
                PathBuf::from("/abs/one"),
                PathBuf::from("/repository/two words"),
            ]
        );
    }

    #[test]
    fn a_line_git_would_refuse_is_refused() {
        assert!(parse(b"key = value\n", Path::new("/c")).is_err());
        assert!(parse(b"[core\n", Path::new("/c")).is_err());
        assert!(parse(b"[core]\nbad key = 1\n", Path::new("/c")).is_err());
    }
}
