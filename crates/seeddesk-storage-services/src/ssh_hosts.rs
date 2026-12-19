//! Passive choices from OpenSSH configuration, never a configuration evaluator.
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
};

#[derive(Default)]
pub struct Inventory {
    pub hosts: Vec<String>,
    pub notes: Vec<String>,
}

pub fn discover(home: &Path, system: &Path) -> Inventory {
    let mut scan = Scan {
        home,
        hosts: BTreeSet::new(),
        notes: BTreeSet::new(),
        files: 0,
        bytes: 0,
        stack: Vec::new(),
    };
    scan.file(&home.join(".ssh/config"), &home.join(".ssh"), &mut false);
    scan.file(
        system,
        system.parent().unwrap_or(Path::new("/etc/ssh")),
        &mut false,
    );
    Inventory {
        hosts: scan.hosts.into_iter().collect(),
        notes: scan.notes.into_iter().collect(),
    }
}

struct Scan<'a> {
    home: &'a Path,
    hosts: BTreeSet<String>,
    notes: BTreeSet<String>,
    files: usize,
    bytes: usize,
    stack: Vec<PathBuf>,
}

impl Scan<'_> {
    fn note(&mut self, text: &str) {
        self.notes.insert(text.into());
    }
    fn file(&mut self, path: &Path, base: &Path, conditional: &mut bool) {
        if self.files >= 128 || self.bytes >= 1024 * 1024 || self.stack.len() >= 16 {
            self.note("SSH configuration discovery reached its size or inclusion limit. You can still type a target.");
            return;
        }
        let Ok(canonical) = fs::canonicalize(path) else {
            return;
        };
        if self.stack.contains(&canonical) {
            self.note("A recursive SSH Include was left out of the server list.");
            return;
        }
        let Ok(file) = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
        else {
            self.note("Some SSH configuration could not be read. You can still type a target.");
            return;
        };
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return;
        }
        let mut text = String::new();
        if file
            .take((1024 * 1024 - self.bytes + 1) as u64)
            .read_to_string(&mut text)
            .is_err()
        {
            self.note("Some SSH configuration is not readable text.");
            return;
        }
        self.bytes += text.len();
        self.files += 1;
        if self.bytes > 1024 * 1024 {
            self.note("SSH configuration is too large to list completely.");
            return;
        }
        self.stack.push(canonical);
        for line in text.lines() {
            let Some(words) = words(line) else {
                self.note("Some SSH configuration syntax could not be listed statically.");
                continue;
            };
            let Some(keyword) = words.first() else {
                continue;
            };
            match keyword.to_ascii_lowercase().as_str() {
                "host" => {
                    *conditional = words[1..] != ["*"];
                    for host in &words[1..] {
                        if !host.is_empty() && !host.starts_with('-') && !host.chars().any(|c| c.is_whitespace() || c.is_control() || "!*?[],:/\\".contains(c)) && self.hosts.len() < 512 {
                            self.hosts.insert(host.clone());
                        }
                    }
                },
                "match" => { *conditional = true; self.note("Conditional SSH rules are applied only by OpenSSH when you connect."); },
                "include" if *conditional => self.note("Aliases in conditional Include files are not listed. You can type their target; OpenSSH decides which rules apply when connecting."),
                "include" => for pattern in &words[1..] {
                    if pattern.contains('%') || pattern.contains('$') || (pattern.starts_with('~') && !pattern.starts_with("~/")) {
                        self.note("A dynamically determined SSH Include is not part of the static server list."); continue;
                    }
                    let pattern = if let Some(relative) = pattern.strip_prefix("~/") { self.home.join(relative) } else { base.join(pattern) };
                    let (paths, limited) = expand(&pattern);
                    if limited { self.note("An SSH Include pattern reached the discovery limit."); }
                    for path in paths { self.file(&path, base, conditional); }
                },
                _ => {},
            }
        }
        self.stack.pop();
    }
}

fn words(line: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut escaped = false;
    for c in line.chars() {
        if escaped {
            word.push(c);
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                word.push(c);
            }
            continue;
        }
        if c == '\'' || c == '"' {
            quote = Some(c);
        } else if c == '#' {
            break;
        } else if c.is_whitespace()
            || (c == '=' && (out.is_empty() || (out.len() == 1 && word.is_empty())))
        {
            if !word.is_empty() {
                out.push(std::mem::take(&mut word));
            }
        } else {
            word.push(c);
        }
    }
    if quote.is_some() || escaped {
        return None;
    }
    if !word.is_empty() {
        out.push(word);
    }
    Some(out)
}

fn expand(pattern: &Path) -> (Vec<PathBuf>, bool) {
    let mut paths = vec![PathBuf::new()];
    let mut visited = 0;
    for part in pattern.components() {
        if part == Component::RootDir {
            paths = vec![PathBuf::from("/")];
            continue;
        }
        let part = part.as_os_str();
        let Some(text) = part.to_str() else {
            return (Vec::new(), true);
        };
        if !text.contains(['*', '?', '[']) {
            for path in &mut paths {
                path.push(part);
            }
            continue;
        }
        let mut next = Vec::new();
        for path in paths {
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries.flatten() {
                    visited += 1;
                    if visited > 4096 {
                        return (next, true);
                    }
                    if entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| wildcard(text.as_bytes(), name.as_bytes()))
                    {
                        next.push(entry.path());
                    }
                }
            }
        }
        next.sort();
        paths = next;
    }
    (paths, false)
}

fn wildcard(pattern: &[u8], value: &[u8]) -> bool {
    let (Ok(pattern), Ok(value)) = (
        std::ffi::CString::new(pattern),
        std::ffi::CString::new(value),
    ) else {
        return false;
    };
    // POSIX pathname pattern matching only; this does not evaluate commands.
    unsafe { libc::fnmatch(pattern.as_ptr(), value.as_ptr(), libc::FNM_PERIOD) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aliases_are_passive_and_includes_are_bounded() {
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        fs::create_dir(&ssh).unwrap();
        fs::create_dir(ssh.join("conf.d")).unwrap();
        seeddesk_atomic_file::write(ssh.join("config"), "Include conf.d/*\nHost work logs *.example !excluded\n HostName 127.0.0.1\n Port 2200\nMatch exec \"touch SHOULD_NEVER_EXIST\"\n Include conditional\nHost final\n").unwrap();
        seeddesk_atomic_file::write(
            ssh.join("conf.d/one"),
            "Host=\"first\" second # comment\nHost *\nInclude config\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(ssh.join("conditional"), "Host hidden\n").unwrap();
        let inventory = discover(home.path(), &home.path().join("system"));
        assert_eq!(
            inventory.hosts,
            ["final", "first", "logs", "second", "work"]
        );
        assert!(!inventory.notes.is_empty());
        assert!(!home.path().join("SHOULD_NEVER_EXIST").exists());
    }
}
