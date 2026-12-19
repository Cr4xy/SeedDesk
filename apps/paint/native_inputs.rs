//! GCC dependency-file paths, without evaluating Make syntax or using a shell.
use std::path::PathBuf;

pub fn dependencies(text: &str) -> Result<Vec<PathBuf>, &'static str> {
    let mut escaped = false;
    let mut separator = None;
    for (index, character) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' => escaped = true,
            ':' => {
                separator = Some(index);
                break;
            }
            _ => {}
        }
    }
    let rest = &text[separator.ok_or("missing dependency rule separator")? + 1..];
    let mut paths = Vec::new();
    let mut path = String::new();
    let mut characters = rest.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\\' => match characters.next().ok_or("incomplete dependency escape")? {
                '\n' => {}
                '\r' if characters.peek() == Some(&'\n') => {
                    characters.next();
                }
                escaped => path.push(escaped),
            },
            '$' if characters.peek() == Some(&'$') => {
                characters.next();
                path.push('$');
            }
            character if character.is_whitespace() => {
                if !path.is_empty() {
                    paths.push(PathBuf::from(std::mem::take(&mut path)));
                }
            }
            character => path.push(character),
        }
    }
    if !path.is_empty() {
        paths.push(PathBuf::from(path));
    }
    if paths.is_empty() {
        return Err("empty dependency rule");
    }
    Ok(paths)
}

/// The headers a dependency file an earlier build left behind names, or
/// none when that build was cut short and left it unreadable: what it would
/// say is only a hint the compile about to run replaces.
pub fn leftover_dependencies(text: &str) -> Vec<PathBuf> {
    dependencies(text).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_preserve_make_escaped_spaces_hashes_dollars_and_continuations() {
        assert_eq!(dependencies("out\\ dir/object.o: native/qr_shim.cpp /sys/a\\ b.h \\\n /sys/hash\\#.h /sys/dollar$$.h /sys/slash\\\\.h\n").unwrap(),
            ["native/qr_shim.cpp","/sys/a b.h","/sys/hash#.h","/sys/dollar$.h","/sys/slash\\.h"].map(PathBuf::from));
    }
    #[test]
    fn malformed_dependency_files_are_refused() {
        assert!(dependencies("not a rule").is_err());
        assert!(dependencies("object:").is_err());
        assert!(dependencies("object: path\\").is_err());
    }
    #[test]
    fn a_leftover_cut_short_names_nothing_rather_than_failing_the_build() {
        assert!(leftover_dependencies("").is_empty());
        assert!(leftover_dependencies("out/qr_shim.o").is_empty());
        assert_eq!(
            leftover_dependencies("out/qr_shim.o: native/qr_shim.cpp\n"),
            [PathBuf::from("native/qr_shim.cpp")]
        );
    }
}
