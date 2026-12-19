//! NUL-framed, no-renames Git ranges shared by proposal classification.
use anyhow::{anyhow, bail, Context, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NonRegularEntry {
    pub path: String,
    pub old_mode: String,
    pub new_mode: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawDiffPaths {
    pub paths: Vec<String>,
    pub non_regular: Vec<NonRegularEntry>,
}

/// Parse the same metadata once, keeping unsafe modes as evidence rather
/// than hiding a repository from an assessment when it needs manual work.
pub fn inspect_raw_diff_paths(output: &[u8], label: &str) -> Result<RawDiffPaths> {
    let mut fields = output
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty());
    let mut paths = Vec::new();
    let mut non_regular = Vec::new();
    while let Some(header) = fields.next() {
        let path = fields
            .next()
            .ok_or_else(|| anyhow!("{label} raw Git diff ended before its path"))?;
        let header = std::str::from_utf8(header)
            .with_context(|| format!("{label} contains a non-UTF-8 raw diff header"))?;
        let path = std::str::from_utf8(path)
            .with_context(|| format!("{label} contains a non-UTF-8 changed path"))?;
        let columns = header.split_ascii_whitespace().collect::<Vec<_>>();
        if columns.len() != 5 || !columns[0].starts_with(':') {
            bail!("{label} returned malformed raw Git header {header:?}");
        }
        let old_mode = &columns[0][1..];
        let new_mode = columns[1];
        if [old_mode, new_mode]
            .into_iter()
            .any(|mode| !matches!(mode, "000000" | "100644" | "100755"))
        {
            non_regular.push(NonRegularEntry {
                path: path.to_owned(),
                old_mode: old_mode.to_owned(),
                new_mode: new_mode.to_owned(),
            });
        }
        paths.push(path.to_owned());
    }
    Ok(RawDiffPaths { paths, non_regular })
}

/// Refuse either committed side of an unsafe tree entry, before subtracting
/// accounted merges. The accepted modes and manager refusal stay the same.
pub fn parse_raw_diff_paths(output: &[u8], label: &str) -> Result<Vec<String>> {
    let diff = inspect_raw_diff_paths(output, label)?;
    if let Some(entry) = diff.non_regular.first() {
        let (side, mode) = if !matches!(entry.old_mode.as_str(), "000000" | "100644" | "100755") {
            ("old", &entry.old_mode)
        } else {
            ("new", &entry.new_mode)
        };
        bail!("{label} changes non-regular {side} mode {mode} at {}; symlinks, gitlinks, and special entries require manual integration", entry.path);
    }
    Ok(diff.paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_tree_modes_are_checked_and_nul_paths_keep_their_spelling() {
        for old in ["000000", "100644", "100755", "120000", "160000"] {
            for new in ["000000", "100644", "100755", "120000", "160000"] {
                let bytes = format!(":{old} {new} a b M\0a file\tname.md\0");
                let inspected = inspect_raw_diff_paths(bytes.as_bytes(), "fixture").unwrap();
                assert_eq!(inspected.paths, ["a file\tname.md"]);
                let unsafe_mode = [old, new].iter().any(|m| matches!(*m, "120000" | "160000"));
                assert_eq!(!inspected.non_regular.is_empty(), unsafe_mode);
                assert_eq!(
                    parse_raw_diff_paths(bytes.as_bytes(), "fixture").is_err(),
                    unsafe_mode
                );
            }
        }
        for raw in [
            &b":100644 100644 a b M\0"[..],
            &b"bad\0README.md\0"[..],
            &b":100644 100644 a b M\0\xff\0"[..],
        ] {
            assert!(inspect_raw_diff_paths(raw, "fixture").is_err());
        }
    }
}
