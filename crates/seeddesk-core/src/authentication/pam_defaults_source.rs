//! Build-time embedding of every profile's reviewed private PAM default.
use std::{collections::BTreeSet, fmt::Write as _, path::Path};

pub fn paths(document: &str) -> Result<Vec<String>, String> {
    let document: serde_json::Value =
        serde_json::from_str(document).map_err(|error| error.to_string())?;
    let profiles = document["profiles"]
        .as_array()
        .ok_or("host profiles must be an array")?;
    let mut paths = BTreeSet::new();
    for profile in profiles {
        let path = profile["unlock_pam_policy"]
            .as_str()
            .ok_or("every host profile needs an unlock_pam_policy")?;
        if !path.starts_with("config/pam/")
            || path == "config/pam/"
            || !path.split('/').all(|part| {
                !part.is_empty()
                    && part != "."
                    && part != ".."
                    && part.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
                    })
            })
        {
            return Err(format!("invalid unlock policy path {path:?}"));
        }
        paths.insert(path.to_owned());
    }
    if paths.is_empty() {
        return Err("at least one host unlock policy is required".into());
    }
    Ok(paths.into_iter().collect())
}

pub fn generate(
    document: &str,
    mut read: impl FnMut(&Path) -> Result<String, String>,
) -> Result<String, String> {
    let mut output = String::from("pub(super) const DEFAULT_SERVICES: &[(&str, &str)] = &[\n");
    for path in paths(document)? {
        let policy = read(Path::new(&path))?;
        if policy.is_empty() || policy.len() > 65536 || policy.contains('\0') {
            return Err(format!(
                "unlock policy {path} must be bounded, nonempty text"
            ));
        }
        for kind in ["auth", "account"] {
            if !policy.lines().any(|line| {
                line.split('#')
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .next()
                    .is_some_and(|word| word.trim_start_matches('-').eq_ignore_ascii_case(kind))
            }) {
                return Err(format!(
                    "unlock policy {path} needs an explicit {kind} stack"
                ));
            }
        }
        // Compile the very bytes validated above. Runtime never needs a checkout.
        writeln!(output, "    ({path:?}, {policy:?}),").map_err(|error| error.to_string())?;
    }
    output.push_str("];\n");
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_added_profile_embeds_its_policy_without_a_registry_edit() {
        let document = r#"{"profiles":[{"unlock_pam_policy":"config/pam/a"},{"unlock_pam_policy":"config/pam/b"},{"unlock_pam_policy":"config/pam/a"}]}"#;
        let mut read_paths = Vec::new();
        let generated = generate(document, |path| {
            read_paths.push(path.to_owned());
            Ok(format!(
                "# {}\nauth required pam_unix.so\naccount required pam_unix.so\n",
                path.display()
            ))
        })
        .unwrap();
        assert_eq!(
            read_paths,
            [Path::new("config/pam/a"), Path::new("config/pam/b")]
        );
        assert_eq!(generated.matches("(\"config/pam/").count(), 2);
        assert!(generated.contains("# config/pam/b"));
    }

    #[test]
    fn invalid_paths_missing_files_and_incomplete_policies_refuse_embedding() {
        for path in [
            "",
            "config/pam/../policy",
            "/config/pam/a",
            "config/pam/",
            "config/pam/a//b",
        ] {
            let document = serde_json::json!({"profiles":[{"unlock_pam_policy":path}]}).to_string();
            assert!(paths(&document).is_err(), "{path}");
        }
        let document = r#"{"profiles":[{"unlock_pam_policy":"config/pam/a"}]}"#;
        assert!(generate(document, |_| Err("missing policy".into())).is_err());
        for policy in [
            "",
            "# auth account\n",
            "auth required pam_unix.so\n",
            "auth required pam_unix.so\naccount required pam_unix.so\0",
        ] {
            assert!(generate(document, |_| Ok(policy.into())).is_err());
        }
    }
}
