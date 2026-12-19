//! Shared std-only PAM scanner for the runtime and fixed package publisher.

macro_rules! bail { ($($argument:tt)*) => { return Err(std::io::Error::other(format!($($argument)*))) }; }
trait Context<T> {
    fn with_context(self, message: impl FnOnce() -> String) -> Result<T>;
}
impl<T, E: std::fmt::Display> Context<T> for std::result::Result<T, E> {
    fn with_context(self, message: impl FnOnce() -> String) -> Result<T> {
        self.map_err(|error| std::io::Error::other(format!("{}: {error}", message())))
    }
}

use std::hash::{Hash, Hasher};
use std::io::Result;
use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    os::unix::{ffi::OsStringExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
};

/// PAM handles control expressions and module results itself. This scan only
/// finds includes and known privilege-dependent modules; it does not flatten
/// stacks, change their order, or reinterpret sufficient/optional/jump rules.
#[derive(Debug, PartialEq, Eq)]
pub struct Rule {
    pub kind: &'static str,
    pub include: bool,
    pub target: OsString,
}

#[cfg(test)]
pub fn logical_lines(config: &str) -> String {
    // Only ASCII syntax is removed or replaced; valid UTF-8 stays valid.
    String::from_utf8(assemble(config.as_bytes())).expect("PAM line assembly preserves UTF-8")
}

pub fn assemble(config: &[u8]) -> Vec<u8> {
    // Linux-PAM discards comments before joining continued lines and skips
    // blank/comment-only lines within a continuation. Work in bytes, as PAM
    // does: included files may contain non-UTF-8 comments or pathnames.
    let mut logical = Vec::new();
    for line in config.split(|b| *b == b'\n') {
        let line = &line[..line.iter().position(|b| *b == 0).unwrap_or(line.len())];
        let line = &line[line
            .iter()
            .take_while(|b| matches!(**b, b' ' | b'\t' | b'\n'))
            .count()..];
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        if let Some(end) = line.iter().position(|b| *b == b'#') {
            logical.extend_from_slice(&line[..end]);
            logical.push(b'\n');
        } else {
            let line = &line[..line.len()
                - line
                    .iter()
                    .rev()
                    .take_while(|b| matches!(**b, b' ' | b'\t' | b'\n'))
                    .count()];
            if let Some(before) = line.strip_suffix(b"\\") {
                logical.extend_from_slice(before);
                logical.push(b' ');
            } else {
                logical.extend_from_slice(line);
                logical.push(b'\n');
            }
        }
    }
    logical
}

// PAM tokens use only space/tab/newline separators. Brackets strip their
// edges and quote any token, not just a control expression; \] escapes ].
fn token(input: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    let input = &input[input
        .iter()
        .take_while(|b| matches!(**b, b' ' | b'\t' | b'\n'))
        .count()..];
    if input.is_empty() {
        return None;
    }
    if input[0] != b'[' {
        let end = input
            .iter()
            .position(|b| matches!(*b, b' ' | b'\t' | b'\n'))
            .unwrap_or(input.len());
        return Some((input[..end].to_vec(), &input[end..]));
    }
    let mut value = Vec::new();
    let mut index = 1;
    while index < input.len() && input[index] != b']' {
        if input[index] == b'\\' && input.get(index + 1) == Some(&b']') {
            index += 1;
        }
        value.push(input[index]);
        index += 1;
    }
    Some((value, &input[(index + usize::from(index < input.len()))..]))
}

#[cfg(test)]
pub fn rules(config: &str) -> impl Iterator<Item = Rule> + '_ {
    rules_bytes(config.as_bytes())
}

pub fn rules_bytes(config: &[u8]) -> impl Iterator<Item = Rule> + '_ {
    config.split(|b| *b == b'\n').filter_map(|line| {
        let (kind, rest) = token(line)?;
        let kind = kind.strip_prefix(b"-").unwrap_or(&kind);
        let kind = ["auth", "account", "password", "session", "@include"]
            .into_iter()
            .find(|k| kind.eq_ignore_ascii_case(k.as_bytes()))?;
        if kind == "@include" {
            return Some(Rule {
                kind,
                include: true,
                target: OsString::from_vec(token(rest).map(|(value, _)| value).unwrap_or_default()),
            });
        }
        let (control, rest) = token(rest)?;
        Some(Rule {
            kind,
            include: control.eq_ignore_ascii_case(b"include")
                || control.eq_ignore_ascii_case(b"substack"),
            target: OsString::from_vec(token(rest).map(|(value, _)| value).unwrap_or_default()),
        })
    })
}

/// `planned` is used only for a private default launch will install/update.
/// Its installer publishes these same embedded bytes mode 0644. Every real
/// helper attempt reads the installed file; there is no transaction fallback.
pub fn verify(
    path: &Path,
    confdir: Option<&Path>,
    planned: Option<&str>,
    home: &Path,
) -> Result<()> {
    scan(Path::new("/"), path, confdir, planned, home)
}

pub fn scan(
    root: &Path,
    path: &Path,
    confdir: Option<&Path>,
    planned: Option<&str>,
    home: &Path,
) -> Result<()> {
    scan_fingerprint(root, path, confdir, planned, home).map(|_| ())
}

pub fn scan_fingerprint(
    root: &Path,
    path: &Path,
    confdir: Option<&Path>,
    planned: Option<&str>,
    home: &Path,
) -> Result<u64> {
    let mut fingerprint = std::collections::hash_map::DefaultHasher::new();
    // Use a work list rather than a Rust recursion limit. Readable system
    // stacks keep their existing size/depth interface; PAM owns its limits.
    let mut pending = vec![(path.to_path_buf(), None::<String>, Vec::<PathBuf>::new())];
    let mut visited = BTreeSet::new();
    while let Some((path, kind, mut parents)) = pending.pop() {
        let resolved = if planned.is_some() && parents.is_empty() {
            path.clone()
        } else {
            fs::canonicalize(&path).with_context(|| unreadable(&path))?
        };
        let key = (resolved.clone(), kind.clone());
        if parents.contains(&resolved) {
            bail!("The unlock PAM policy has cyclic includes at {}; repair its include chain; see docs/agents/reference/UNLOCKING.md", path.display());
        }
        if visited.contains(&key) {
            continue;
        }
        let contents = if parents.is_empty() {
            planned
                .map(|config| config.as_bytes().to_vec())
                .map(Ok)
                .unwrap_or_else(|| read_policy(&path))?
        } else {
            read_policy(&path)?
        };
        path.hash(&mut fingerprint);
        contents.hash(&mut fingerprint);
        parents.push(resolved);
        let logical = assemble(&contents);
        for rule in rules_bytes(&logical) {
            if kind
                .as_deref()
                .is_some_and(|kind| !rule.kind.eq_ignore_ascii_case(kind))
                && !rule.kind.eq_ignore_ascii_case("@include")
            {
                continue;
            }
            if rule.include {
                let included = resolve(root, &rule.target, confdir)?;
                let included_kind = if rule.kind.eq_ignore_ascii_case("@include") {
                    kind.clone()
                } else {
                    Some(rule.kind.to_ascii_lowercase())
                };
                pending.push((included, included_kind, parents.clone()));
            } else if ["auth", "account"]
                .iter()
                .any(|k| rule.kind.eq_ignore_ascii_case(k))
            {
                verify_module(&path, &rule, home)?;
            }
        }
        visited.insert(key);
    }
    Ok(fingerprint.finish())
}

pub fn resolve(root: &Path, target: &OsStr, confdir: Option<&Path>) -> Result<PathBuf> {
    let target = Path::new(target);
    if target.as_os_str().is_empty() {
        bail!("The unlock PAM policy has an empty include; repair its include rule; see docs/agents/reference/UNLOCKING.md");
    }
    if target.is_absolute() {
        return Ok(root.join(target.strip_prefix("/").map_err(std::io::Error::other)?));
    }
    if let Some(directory) = confdir {
        return Ok(directory.join(target));
    }
    // Preserve the supported host's PAM lookup order, but never bypass an
    // unreadable administrator include by reading a vendor replacement.
    for directory in ["etc/pam.d", "usr/lib/pam.d"] {
        let path = root.join(directory).join(target);
        match fs::symlink_metadata(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(error).with_context(|| format!("Screen unlocking cannot inspect {}; grant the session user access to this policy; see docs/agents/reference/UNLOCKING.md", path.display())),
        }
    }
    bail!("Screen unlocking cannot find PAM include {}; install the included policy or repair its path; see docs/agents/reference/UNLOCKING.md", target.display())
}

fn read_policy(path: &Path) -> Result<Vec<u8>> {
    // Keep existing ownership/write checks on the top-level service only; included files use PAM's
    // normal symlink resolution and the target user's real access without extra ownership, write,
    // or size limits.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(0x800)
        .open(path)
        .with_context(|| unreadable(path))?;
    let mut config = Vec::new();
    (&file)
        .read_to_end(&mut config)
        .with_context(|| unreadable(path))?;
    Ok(config)
}

fn unreadable(path: &Path) -> String {
    format!("Screen unlocking cannot read {}; keep the selected service root-owned and protected from group/other writes, grant the session user read access and search access to its parents (normally file mode 0644 and directory mode 0755); see docs/agents/reference/UNLOCKING.md", path.display())
}

pub fn verify_module(path: &Path, rule: &Rule, home: &Path) -> Result<()> {
    let module = Path::new(&rule.target)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if ["pam_faillock.so", "pam_tally2.so", "pam_tally.so"].contains(&module) {
        bail!("Unlock policy {} uses {module}, whose failure counter can silently skip updates without root. Configure /etc/pam.d/seeddesk-unlock with auth and account stacks that enforce their policy as the session user, without this module; keep the machine's other login policies unchanged; see docs/agents/reference/UNLOCKING.md", path.display());
    }
    if module == "pam_ecryptfs.so" && rule.kind.eq_ignore_ascii_case("auth") {
        let marker = home.join(".ecryptfs/auto-mount");
        match fs::metadata(&marker) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Ok(_) => bail!("Unlock policy {} uses pam_ecryptfs for configured encryption at {}. It silently skips key loading without root. Configure an unlock stack that needs no encryption setup; keep encryption setup in the login policy; see docs/agents/reference/UNLOCKING.md", path.display(), marker.display()),
            Err(error) => return Err(error).with_context(|| format!("Screen unlocking cannot inspect {}; repair the session user's access before using pam_ecryptfs; see docs/agents/reference/UNLOCKING.md", marker.display())),
        }
    }
    Ok(())
}
