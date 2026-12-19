//! Build-time projection of the complete, validated host declarations.
use crate::{host_profile_source, native_packages::Backend};
use anyhow::Result;
use std::collections::BTreeSet;

pub fn replacements(text: &str) -> Result<BTreeSet<(String, String)>> {
    let mut pairs = BTreeSet::new();
    for profile in host_profile_source::all_resolutions(text)? {
        if profile.backend == Backend::Dpkg {
            for package in profile.packages {
                if package.need_id == "crash-reports" {
                    for replaced in package.replaces {
                        pairs.insert((package.name.clone(), replaced));
                    }
                }
            }
        }
    }
    Ok(pairs)
}

pub fn generate(text: &str) -> Result<String> {
    let mut source = String::from("const DECLARED: &[(&str, &str)] = &[\n");
    for (provider, replaced) in replacements(text)? {
        source.push_str(&format!("    ({provider:?}, {replaced:?}),\n"));
    }
    source.push_str("];\n");
    Ok(source)
}

#[cfg(test)]
#[path = "host_provider_source_tests.rs"]
mod tests;
