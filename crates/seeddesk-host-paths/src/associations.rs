//! One reading of a person's application associations, for every app that
//! shows or changes one.
//!
//! The MIME Applications specification puts a person's choices in a short list
//! of files consulted in a fixed order, and every desktop on the machine reads
//! that same list. This module is that order, once: which files there are,
//! which of them a person can write, what the three association groups in each
//! of them mean, and how a choice is recorded so that the next program to look
//! finds it.
//!
//! Two questions are deliberately kept apart. **What opens this today** is
//! [`resolve`], which reads the whole chain including the machine's own files,
//! so a settings window can say that a choice was inherited rather than made.
//! **What did this person choose** is [`user_choice`], which reads only the
//! files a person's own tools write; that is the narrower question a file being
//! opened asks, because a vendor default that cannot start is not a promise
//! anybody made and must not stop the file from opening.
//!
//! Writing is always read-modify-write against the file as it is at that
//! moment, never against a copy held while a window was open: another program
//! on this machine may have written a line between the two, and the whole file
//! is what would be lost. Nothing here holds a parsed file across an edit.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::base_directories::Home;

pub const DEFAULT_GROUP: &str = "[Default Applications]";
/// The group a chosen program is also added to, so a launcher that lists the
/// programs a person has used for a type lists this one.
pub const ADDED_GROUP: &str = "[Added Associations]";
/// The group that takes a program back out of a type's list, whatever the
/// program's own desktop entry claims.
pub const REMOVED_GROUP: &str = "[Removed Associations]";
/// The association identity a repository app is recorded under, which is what
/// lets a table that names handlers by desktop-file identity name one.
pub const SEEDDESK_ASSOCIATION_PREFIX: &str = "seeddesk-";
pub const SEEDDESK_ASSOCIATION_SUFFIX: &str = ".desktop";
pub const SCHEME_PREFIX: &str = "x-scheme-handler/";
pub const DIRECTORY_TYPE: &str = "inode/directory";
/// The longest association file this reads. A real one is a few kilobytes;
/// this stands far above every real machine while keeping a file somebody
/// filled from a script out of a window's frame time.
const MAX_ASSOCIATION_FILE_BYTES: u64 = 1024 * 1024;

/// Which file in the standard order one statement came from, which is the
/// whole of what tells an inherited default from a chosen one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Scope {
    /// `$XDG_CONFIG_HOME/<desktop>-mimeapps.list`: this person's choice for
    /// one desktop, invisible to the others.
    UserDesktop,
    /// `$XDG_CONFIG_HOME/mimeapps.list`: this person's choice, shared with
    /// every other desktop they use. This is where a new choice is written.
    User,
    /// The deprecated user locations under the data home, which older tools
    /// wrote and which still take precedence over the machine's own.
    UserLegacy,
    /// The machine's own files, below the system configuration and data
    /// directories. A choice here was made by whoever installed this system.
    System,
}

impl Scope {
    #[must_use]
    pub const fn is_user(self) -> bool {
        !matches!(self, Self::System)
    }

    /// Whether a statement here is also read by the other desktops this
    /// person uses.
    #[must_use]
    pub const fn is_shared(self) -> bool {
        matches!(self, Self::User | Self::UserLegacy)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::UserDesktop => "your SeedDesk-only settings",
            Self::User => "your settings, shared with your other desktops",
            Self::UserLegacy => "your older application settings",
            Self::System => "this machine's own settings",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Source {
    pub path: PathBuf,
    pub scope: Scope,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Resolution {
    pub mime_type: String,
    pub effective: Option<String>,
    pub origin: Option<Source>,
    /// Everything the winning statement listed, in its own order, so a
    /// settings window can say what would answer if the first were gone.
    pub candidates: Vec<String>,
    /// Some("") is an explicit empty override blocking system defaults.
    pub user_choice: Option<String>,
    pub user_scope: Option<Scope>,
    /// Programs added to this type's list, nearest statement first.
    pub added: Vec<String>,
    /// Programs taken out of this type's list, nearest statement first.
    pub removed: Vec<String>,
}

impl Resolution {
    #[must_use]
    pub fn is_user_override(&self) -> bool {
        self.user_choice.as_deref().is_some_and(|id| !id.is_empty())
    }

    #[must_use]
    pub fn is_shared_with_other_desktops(&self) -> bool {
        self.is_user_override() && self.user_scope.is_some_and(Scope::is_shared)
    }
}

/// Whether a string is an identity an association table can hold: a
/// desktop-file identity as the entry specification bounds it, or one of the
/// names a repository app is recorded under.
#[must_use]
pub fn valid_association_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

#[must_use]
pub fn valid_mime_type(value: &str) -> bool {
    value.len() <= 255
        && value.split_once('/').is_some_and(|(kind, subtype)| {
            !kind.is_empty()
                && !subtype.is_empty()
                && !subtype.contains('/')
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_graphic() && byte != b';' && byte != b'=')
        })
}

#[must_use]
pub fn scheme_type(scheme: &str) -> String {
    format!("{SCHEME_PREFIX}{}", scheme.to_ascii_lowercase())
}

#[must_use]
pub fn type_scheme(mime_type: &str) -> Option<&str> {
    mime_type.strip_prefix(SCHEME_PREFIX)
}

#[must_use]
pub fn seeddesk_association_id(application_id: &str) -> String {
    format!("{SEEDDESK_ASSOCIATION_PREFIX}{application_id}{SEEDDESK_ASSOCIATION_SUFFIX}")
}

#[must_use]
pub fn seeddesk_application_id(association: &str) -> Option<&str> {
    association
        .strip_prefix(SEEDDESK_ASSOCIATION_PREFIX)?
        .strip_suffix(SEEDDESK_ASSOCIATION_SUFFIX)
        .filter(|application| !application.is_empty())
}

/// Splits a SeedDesk association identity into its bare app id and optional
/// repository name (`seeddesk-<id>.desktop` -> `(<id>, None)`,
/// `seeddesk-<id>.<repository>.desktop` -> `(<id>, Some(<repository>))`).
fn split_seeddesk_association(association: &str) -> Option<(&str, Option<&str>)> {
    let rest = seeddesk_application_id(association)?;
    match rest.split_once('.') {
        None => Some((rest, None)),
        Some((id, repository))
            if !id.is_empty()
                && !repository.is_empty()
                && repository.as_bytes()[0].is_ascii_alphanumeric() =>
        {
            Some((id, Some(repository)))
        }
        Some(_) => None,
    }
}

/// The short `seeddesk-<id>.desktop` spelling for a repository-qualified
/// `seeddesk-<id>.<repository>.desktop` identity, or nothing otherwise.
fn short_seeddesk_association(association: &str) -> Option<String> {
    let (id, Some(_)) = split_seeddesk_association(association)? else {
        return None;
    };
    Some(seeddesk_association_id(id))
}

/// Whether a recorded association identity names the same program as
/// `offered`: either identical, or `recorded` is the short
/// `seeddesk-<id>.desktop` form of a repository-qualified `offered`.
#[must_use]
pub fn same_program(recorded: &str, offered: &str) -> bool {
    recorded == offered || short_seeddesk_association(offered).as_deref() == Some(recorded)
}

/// One directory of the environment's search list, or the stated default when
/// it names none.
fn directories(name: &str, default: &str) -> Vec<PathBuf> {
    let value = std::env::var(name).unwrap_or_default();
    let value = if value.trim().is_empty() {
        default.to_owned()
    } else {
        value
    };
    value
        .split(':')
        .filter(|entry| !entry.is_empty() && Path::new(entry).is_absolute())
        .map(PathBuf::from)
        .collect()
}

fn desktop_names() -> Vec<String> {
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .map(str::trim)
        .filter(|desktop| {
            !desktop.is_empty()
                && desktop
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Every association file this machine holds, in the order the specification
/// consults them: this person's own first, then the machine's.
#[must_use]
pub fn chain() -> Vec<Source> {
    let Some(home) = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
    else {
        return Vec::new();
    };
    let desktops = desktop_names();
    let config_home = Home::Config.below(&home);
    let data_home = Home::Data.below(&home);
    let config_dirs = directories("XDG_CONFIG_DIRS", "/etc/xdg");
    let data_dirs = directories("XDG_DATA_DIRS", "/usr/local/share:/usr/share");

    chain_for(
        &config_home,
        &data_home,
        &config_dirs,
        &data_dirs,
        &desktops,
    )
}

#[must_use]
pub fn user_chain() -> Vec<Source> {
    chain()
        .into_iter()
        .filter(|source| source.scope.is_user())
        .collect()
}

/// Shared user mimeapps path written by xdg-mime default and read by other desktops; errors if HOME
/// is unset.
pub fn user_default_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "this session names no home directory".to_owned())?;
    Ok(Home::Config.below(&home).join("mimeapps.list"))
}

/// Parsed groups of one association file, cached per read so settings queries over dozens of types
/// do not re-read all chain files per type and stutter UI frames.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct File {
    /// Empty Vec is an explicit override blocking later files.
    pub default: BTreeMap<String, Vec<String>>,
    pub added: BTreeMap<String, Vec<String>>,
    pub removed: BTreeMap<String, Vec<String>>,
}

impl File {
    /// Parses one association file, dropping malformed entries instead of failing so a bad
    /// machine-wide line cannot hide the rest of a user's settings.
    #[must_use]
    pub fn parse(contents: &str) -> Self {
        let mut file = Self::default();
        let mut group = String::new();
        for raw in contents.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                group = line.to_owned();
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            if !valid_mime_type(&key) {
                continue;
            }
            let mut listed = value
                .split(';')
                .map(str::trim)
                .filter(|id| !id.is_empty() && valid_association_id(id))
                .map(str::to_owned)
                .collect::<Vec<_>>();
            match group.as_str() {
                // The first statement in a file is the file's statement: a
                // repeated key says something the first one now contradicts.
                // A repository-qualified default is written as the short
                // identity followed by the full identity for compatibility;
                // collapse that pair back to the full identity.
                DEFAULT_GROUP => {
                    if listed.len() >= 2 {
                        if let (Some((first_id, None)), Some((second_id, Some(_)))) = (
                            split_seeddesk_association(&listed[0]),
                            split_seeddesk_association(&listed[1]),
                        ) {
                            if first_id == second_id {
                                listed.remove(0);
                            }
                        }
                    }
                    file.default.entry(key).or_insert(listed);
                }
                ADDED_GROUP => file.added.entry(key).or_default().extend(listed),
                REMOVED_GROUP => file.removed.entry(key).or_default().extend(listed),
                _ => {}
            }
        }
        file
    }
}

fn read_association_file(path: &Path) -> Option<String> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_ASSOCIATION_FILE_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    files: Vec<(Source, File)>,
}

impl Snapshot {
    #[must_use]
    pub fn current() -> Self {
        Self::of(&chain())
    }

    #[must_use]
    pub fn of(sources: &[Source]) -> Self {
        Self {
            files: sources
                .iter()
                .filter_map(|source| {
                    read_association_file(&source.path)
                        .map(|contents| (source.clone(), File::parse(&contents)))
                })
                .collect(),
        }
    }

    #[must_use]
    pub fn resolve(&self, mime_type: &str) -> Resolution {
        let key = mime_type.to_ascii_lowercase();
        let mut resolution = Resolution {
            mime_type: key.clone(),
            ..Resolution::default()
        };
        let mut decided = false;
        for (source, file) in &self.files {
            if let Some(added) = file.added.get(&key) {
                for id in added {
                    if !resolution.added.contains(id) {
                        resolution.added.push(id.clone());
                    }
                }
            }
            if let Some(removed) = file.removed.get(&key) {
                for id in removed {
                    if !resolution.removed.contains(id) {
                        resolution.removed.push(id.clone());
                    }
                }
            }
            let Some(listed) = file.default.get(&key) else {
                continue;
            };
            if source.scope.is_user() && resolution.user_choice.is_none() {
                resolution.user_choice = Some(listed.first().cloned().unwrap_or_default());
                resolution.user_scope = Some(source.scope);
            }
            if decided {
                continue;
            }
            decided = true;
            resolution.effective = listed.first().cloned();
            resolution.candidates = listed.clone();
            resolution.origin = Some(source.clone());
        }
        resolution
    }

    #[must_use]
    pub fn types(&self) -> Vec<String> {
        let mut types = self
            .files
            .iter()
            .flat_map(|(_, file)| {
                file.default
                    .keys()
                    .chain(file.added.keys())
                    .chain(file.removed.keys())
            })
            .cloned()
            .collect::<Vec<_>>();
        types.sort_unstable();
        types.dedup();
        types
    }

    /// Sorted default identities across all files, bounded by limit because script-generated
    /// association files may still be opened by the settings UI.
    #[must_use]
    pub fn default_identities(&self, limit: usize) -> Vec<String> {
        let mut identities = self
            .files
            .iter()
            .flat_map(|(_, file)| file.default.values())
            .filter_map(|listed| listed.first().cloned())
            .collect::<Vec<_>>();
        identities.sort_unstable();
        identities.dedup();
        identities.truncate(limit);
        identities
    }

    #[must_use]
    pub fn user_choice(&self, mime_type: &str) -> Option<String> {
        let key = mime_type.to_ascii_lowercase();
        self.files
            .iter()
            .filter(|(source, _)| source.scope.is_user())
            .find_map(|(_, file)| file.default.get(&key))
            .and_then(|listed| listed.first().cloned())
    }
}

#[must_use]
pub fn resolve(mime_type: &str) -> Resolution {
    Snapshot::current().resolve(mime_type)
}

#[must_use]
pub fn resolve_in(sources: &[Source], mime_type: &str) -> Resolution {
    Snapshot::of(sources).resolve(mime_type)
}

/// Returns the user's own non-empty choice for mime_type (treating explicit "" and unreadable files
/// as None); ignores machine defaults so a broken system default does not block open fallback.
#[must_use]
pub fn user_choice(mime_type: &str) -> Option<String> {
    user_choice_in(&user_chain(), mime_type)
}

#[must_use]
pub fn user_choice_in(sources: &[Source], mime_type: &str) -> Option<String> {
    Snapshot::of(sources).user_choice(mime_type)
}

/// Records application for mime_types in shared user settings via a fresh read-modify-write
/// (preserving concurrent edits), clears shadowing desktop-specific overrides, and verifies
/// read-back.
pub fn set_default(mime_types: &[String], application: &str) -> Result<(), String> {
    let path = user_default_path()
        .map_err(|reason| format!("Your choice could not be saved: {reason}."))?;
    set_default_in(&chain(), &path, mime_types, application)
}

pub fn reset_default(mime_types: &[String]) -> Result<(), String> {
    reset_default_in(&chain(), mime_types)
}

pub fn checked_types(mime_types: &[String]) -> Result<Vec<String>, String> {
    let mut types: Vec<String> = Vec::new();
    for mime_type in mime_types {
        if !valid_mime_type(mime_type) {
            return Err(format!(
                "{mime_type} is not a file type your settings can state anything about."
            ));
        }
        if !types
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(mime_type))
        {
            types.push(mime_type.clone());
        }
    }
    if types.is_empty() {
        return Err("No file type was named to change.".to_owned());
    }
    Ok(types)
}

fn read_or_empty(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Ok(contents) => Ok(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!(
            "Your choice could not be saved: {} could not be read ({error}).",
            path.display()
        )),
    }
}

fn write_atomically(path: &Path, contents: &str) -> Result<(), String> {
    let failed = |error: std::io::Error| {
        format!(
            "Your choice could not be saved: {} could not be written ({error}).",
            path.display()
        )
    };
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory).map_err(failed)?;
    }
    seeddesk_atomic_file::write(path, contents).map_err(failed)
}

/// One association file, as groups of lines, so a line can be put into the
/// group it belongs to without disturbing the rest of what somebody wrote.
struct Groups {
    preamble: Vec<String>,
    groups: Vec<(String, Vec<String>)>,
}

impl Groups {
    fn parse(contents: &str) -> Self {
        let mut preamble = Vec::new();
        let mut groups: Vec<(String, Vec<String>)> = Vec::new();
        for line in contents.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                groups.push((trimmed.to_owned(), Vec::new()));
            } else if let Some((_, lines)) = groups.last_mut() {
                lines.push(line.to_owned());
            } else {
                preamble.push(line.to_owned());
            }
        }
        Self { preamble, groups }
    }

    fn group_mut(&mut self, heading: &str) -> &mut Vec<String> {
        if let Some(index) = self.groups.iter().position(|(name, _)| name == heading) {
            return &mut self.groups[index].1;
        }
        if let Some((_, lines)) = self.groups.last_mut() {
            if lines.last().is_some_and(|line| !line.trim().is_empty()) {
                lines.push(String::new());
            }
        } else if self
            .preamble
            .last()
            .is_some_and(|line| !line.trim().is_empty())
        {
            self.preamble.push(String::new());
        }
        self.groups.push((heading.to_owned(), Vec::new()));
        &mut self.groups.last_mut().expect("the group was just pushed").1
    }

    fn render(&self) -> String {
        let mut text = String::new();
        for line in &self.preamble {
            text.push_str(line);
            text.push('\n');
        }
        for (heading, lines) in &self.groups {
            text.push_str(heading);
            text.push('\n');
            for line in lines {
                text.push_str(line);
                text.push('\n');
            }
        }
        text
    }
}

fn key_of(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    trimmed.split_once('=').map(|(key, _)| key.trim())
}

fn matches_type(line: &str, mime_type: &str) -> bool {
    key_of(line).is_some_and(|key| key.eq_ignore_ascii_case(mime_type))
}

/// Prefer the caller's exact spelling to a differently cased duplicate. If
/// none matches exactly, keep the first spelling the file already uses.
fn preferred_type_line(lines: &[String], mime_type: &str) -> Option<usize> {
    lines
        .iter()
        .position(|line| key_of(line) == Some(mime_type))
        .or_else(|| lines.iter().position(|line| matches_type(line, mime_type)))
}

fn keep_type_line(lines: &mut Vec<String>, mime_type: &str, keep_at: usize) {
    let mut index = 0;
    lines.retain(|line| {
        let keep = index == keep_at || !matches_type(line, mime_type);
        index += 1;
        keep
    });
}

/// `contents` with `desktop_id` as the default for `mime_type`: its line in
/// the default group replaced or added, and the program added to the front
/// of the type's added associations. Everything else stays as written.
pub fn with_default(contents: &str, mime_type: &str, desktop_id: &str) -> String {
    let mut groups = Groups::parse(contents);
    let short_owned = short_seeddesk_association(desktop_id);
    let default_value = match short_owned.as_deref() {
        Some(short) => format!("{short};{desktop_id}"),
        None => desktop_id.to_owned(),
    };
    let short_id = short_owned.as_deref().unwrap_or(desktop_id);
    let defaults = groups.group_mut(DEFAULT_GROUP);
    match preferred_type_line(defaults, mime_type) {
        Some(index) => {
            let key = key_of(&defaults[index]).expect("the matching line has a key");
            defaults[index] = format!("{key}={default_value};");
            keep_type_line(defaults, mime_type, index);
        }
        None => {
            // Before a trailing blank line, so the group's spacing is kept.
            let at = defaults
                .iter()
                .rposition(|existing| !existing.trim().is_empty())
                .map_or(0, |last| last + 1);
            defaults.insert(at, format!("{mime_type}={default_value};"));
        }
    }
    let added = groups.group_mut(ADDED_GROUP);
    match preferred_type_line(added, mime_type) {
        Some(index) => {
            let key = key_of(&added[index]).expect("the matching line has a key");
            let mut listed = vec![short_id.to_owned()];
            // Preserve the program order across duplicate lines as well. IDs
            // are case-sensitive even though the MIME keys are not.
            for existing in added.iter().filter(|line| matches_type(line, mime_type)) {
                let (_, programs) = existing.split_once('=').expect("the line has a key");
                listed.extend(
                    programs
                        .split(';')
                        .map(str::trim)
                        .filter(|program| !program.is_empty() && *program != short_id)
                        .map(str::to_owned),
                );
            }
            added[index] = format!("{key}={};", listed.join(";"));
            keep_type_line(added, mime_type, index);
        }
        None => {
            let at = added
                .iter()
                .rposition(|existing| !existing.trim().is_empty())
                .map_or(0, |last| last + 1);
            added.insert(at, format!("{mime_type}={short_id};"));
        }
    }
    remove_id(&mut groups, mime_type, short_id);
    groups.render()
}

fn remove_id(groups: &mut Groups, mime_type: &str, desktop_id: &str) -> bool {
    let mut changed = false;
    for (heading, lines) in &mut groups.groups {
        if heading != REMOVED_GROUP {
            continue;
        }
        lines.retain_mut(|line| {
            if !matches_type(line, mime_type) {
                return true;
            }
            let (key, values) = line.split_once('=').expect("a matching line has a value");
            let listed = values
                .split(';')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .collect::<Vec<_>>();
            if !listed.contains(&desktop_id) {
                return true;
            }
            let kept = listed
                .into_iter()
                .filter(|id| *id != desktop_id)
                .collect::<Vec<_>>();
            changed = true;
            if kept.is_empty() {
                return false;
            }
            *line = format!("{key}={};", kept.join(";"));
            true
        });
    }
    changed
}

fn without_removal(contents: &str, mime_type: &str, desktop_id: &str) -> Option<String> {
    let mut groups = Groups::parse(contents);
    let short_owned = short_seeddesk_association(desktop_id);
    let short_id = short_owned.as_deref().unwrap_or(desktop_id);
    remove_id(&mut groups, mime_type, short_id).then(|| groups.render())
}

/// `contents` with no default for `mime_type`, or nothing when it stated
/// none — so a file that says nothing about the type is never rewritten.
pub fn without_default(contents: &str, mime_type: &str) -> Option<String> {
    let mut groups = Groups::parse(contents);
    let mut changed = false;
    for (heading, defaults) in &mut groups.groups {
        if heading == DEFAULT_GROUP {
            let before = defaults.len();
            defaults.retain(|existing| !matches_type(existing, mime_type));
            changed |= defaults.len() != before;
        }
    }
    changed.then(|| groups.render())
}

/// Save a group against the current text of the stated chain. The destination
/// must be its shared user file. No snapshot held by a window is written back.
pub fn set_default_in(
    sources: &[Source],
    path: &Path,
    mime_types: &[String],
    application: &str,
) -> Result<(), String> {
    if !valid_association_id(application) {
        return Err("That program has no identity your settings can record.".to_owned());
    }
    if !sources
        .iter()
        .any(|source| source.scope == Scope::User && source.path == path)
    {
        return Err("Your shared application settings could not be found.".to_owned());
    }
    let types = checked_types(mime_types)?;
    let mut contents = read_or_empty(path)?;
    for mime_type in &types {
        contents = with_default(&contents, mime_type, application);
    }
    write_atomically(path, &contents)?;
    for source in sources
        .iter()
        .take_while(|source| source.path != path)
        .filter(|source| source.scope.is_user())
    {
        clear_in_file(&source.path, &types, Some(application))?;
    }
    confirm_in(sources, &types, Some(application))
}

/// Remove only the requested default statements from every user scope,
/// including legacy files that would otherwise become the next override.
pub fn reset_default_in(sources: &[Source], mime_types: &[String]) -> Result<(), String> {
    let types = checked_types(mime_types)?;
    for source in sources.iter().filter(|source| source.scope.is_user()) {
        clear_in_file(&source.path, &types, None)?;
    }
    confirm_in(sources, &types, None)
}

fn clear_in_file(path: &Path, types: &[String], application: Option<&str>) -> Result<(), String> {
    let existing = read_or_empty(path)?;
    let mut cleared = existing.clone();
    for mime_type in types {
        if let Some(next) = without_default(&cleared, mime_type) {
            cleared = next;
        }
        if let Some(application) = application {
            if let Some(next) = without_removal(&cleared, mime_type, application) {
                cleared = next;
            }
        }
    }
    if cleared != existing {
        write_atomically(path, &cleared)?;
    }
    Ok(())
}

fn confirm_in(sources: &[Source], types: &[String], expected: Option<&str>) -> Result<(), String> {
    let snapshot = Snapshot::of(sources);
    for mime_type in types {
        if snapshot.user_choice(mime_type).as_deref() != expected {
            return Err(format!("The application setting for {mime_type} could not be confirmed. Refresh the list and check your application settings before trying again."));
        }
    }
    Ok(())
}

/// The standard search order with already resolved session base directories.
/// No files are read and no program is validated by its Exec command here.
#[must_use]
pub fn chain_for(
    config_home: &Path,
    data_home: &Path,
    config_dirs: &[PathBuf],
    data_dirs: &[PathBuf],
    desktops: &[String],
) -> Vec<Source> {
    let mut sources = Vec::new();
    let mut push = |directory: &Path, scope: Scope| {
        for desktop in desktops {
            sources.push(Source {
                path: directory.join(format!("{desktop}-mimeapps.list")),
                scope: if scope == Scope::User {
                    Scope::UserDesktop
                } else {
                    scope
                },
            });
        }
        sources.push(Source {
            path: directory.join("mimeapps.list"),
            scope,
        });
    };
    push(config_home, Scope::User);
    for directory in config_dirs {
        push(directory, Scope::System);
    }
    push(&data_home.join("applications"), Scope::UserLegacy);
    for directory in data_dirs {
        push(&directory.join("applications"), Scope::System);
    }
    // Legacy xdg-utils user file; still a user choice, not a system default.
    sources.push(Source {
        path: data_home.join("applications").join("defaults.list"),
        scope: Scope::UserLegacy,
    });
    sources
}
