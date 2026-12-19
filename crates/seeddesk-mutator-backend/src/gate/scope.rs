//! How a build receipt records what its accepted gate left behind, and
//! whether that is what the preview a chat offers is made of.

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::repository_apps::{GateScope, GateSelection, PreviewScope};

/// Serializes a gate scope onto one receipt line (canonical app order, space-delimited since app
/// IDs have no spaces); legacy words beyond `full`/`apps` remain for `decode_gate_scope`.
pub fn encode_gate_scope(scope: &GateScope) -> String {
    match scope {
        GateScope::Full => "full".to_owned(),
        GateScope::Mutator => "mutator".to_owned(),
        GateScope::Apps {
            application_ids,
            theme_references,
        } => {
            let mut encoded = String::from("apps");
            for identifier in application_ids.iter().chain(theme_references) {
                encoded.push(' ');
                encoded.push_str(identifier);
            }
            encoded
        }
        GateScope::Desktop { application_ids } => {
            let mut encoded = String::from("desktop");
            for identifier in application_ids {
                encoded.push(' ');
                encoded.push_str(identifier);
            }
            encoded
        }
        GateScope::MutatorApps { application_ids } => {
            format!("mutator_apps {}", application_ids.join(" "))
        }
        GateScope::DesktopMutator { application_ids } => std::iter::once("desktop_mutator")
            .chain(application_ids.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

pub fn decode_gate_scope(encoded: &str) -> Result<GateScope> {
    let mut fields = encoded.split(' ');
    let route = fields.next().unwrap_or_default();
    let identifiers = fields.map(ToOwned::to_owned).collect::<Vec<_>>();
    let scope = match route {
        "full" if identifiers.is_empty() => GateScope::Full,
        "mutator" if identifiers.is_empty() => GateScope::Mutator,
        "apps" => {
            let (themes, apps): (Vec<String>, Vec<String>) = identifiers
                .into_iter()
                .partition(|id| id.starts_with("repository:"));
            GateScope::assets(apps, themes)?
        }
        "desktop" => GateScope::Desktop {
            application_ids: identifiers,
        },
        "mutator_apps" => GateScope::MutatorApps {
            application_ids: identifiers,
        },
        "desktop_mutator" => GateScope::DesktopMutator {
            application_ids: identifiers,
        },
        _ => bail!("Mutator build receipt has an invalid gate scope"),
    };
    scope
        .validate()
        .context("Mutator build receipt has an invalid gate scope")?;
    Ok(scope)
}

pub fn encode_gate_selection(selection: &GateSelection) -> String {
    match selection {
        GateSelection::NoGate => "none".to_owned(),
        GateSelection::Gate(scope) => format!("gate {}", encode_gate_scope(scope)),
    }
}

pub fn decode_gate_selection(encoded: &str) -> Result<GateSelection> {
    if encoded == "none" {
        return Ok(GateSelection::NoGate);
    }
    let scope = encoded
        .strip_prefix("gate ")
        .context("Mutator build receipt has an invalid gate selection")?;
    Ok(GateSelection::Gate(decode_gate_scope(scope)?))
}

/// Checks that an accepted proof matches the chat's current preview kind (ignoring specific app
/// lists and rejecting widening or narrowing); pre-job-gate non-app routes count as a complete
/// generation.
pub fn ensure_accepted_preview(chat: &PreviewScope, accepted: &PreviewScope) -> Result<()> {
    ensure!(
        accepted.same_kind(chat),
        "the accepted build did not hand over {}; run make check for this revision again",
        preview_description(chat)
    );
    Ok(())
}

pub fn preview_description(preview: &PreviewScope) -> &'static str {
    match preview {
        PreviewScope::Documentation => "a documentation revision",
        PreviewScope::Registry {
            theme_references, ..
        } if !theme_references.is_empty() => "the changed assets",
        PreviewScope::Registry { .. } => "the changed applications",
        PreviewScope::Bundle => "a complete generation",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipts_older_gates_wrote_still_read_as_complete_generations() {
        for scope in [
            GateScope::desktop_mutator(Vec::new()).unwrap(),
            GateScope::desktop_mutator(["notepad".to_owned(), "paint".to_owned()]).unwrap(),
            GateScope::mutator_apps(["paint".to_owned()]).unwrap(),
        ] {
            assert_eq!(
                decode_gate_scope(&encode_gate_scope(&scope)).unwrap(),
                scope
            );
            assert!(crate::gate::candidate::gate_left_a_bootable_generation(
                &scope
            ));
            // A proof one of these retired routes retained is a bundle
            // preview's.
            assert_eq!(
                PreviewScope::of_gate_selection(&GateSelection::Gate(scope)),
                PreviewScope::Bundle
            );
        }
        for invalid in [
            "mutator_apps",
            "desktop_mutator Bad_App",
            "desktop_mutator paint paint",
        ] {
            assert!(decode_gate_scope(invalid).is_err());
        }
        assert_eq!(decode_gate_scope("mutator").unwrap(), GateScope::Mutator);
        assert_eq!(
            decode_gate_scope("desktop").unwrap(),
            GateScope::desktop(Vec::new()).unwrap()
        );
    }

    #[test]
    fn an_accepted_proof_serves_the_same_kind_of_preview_whatever_applications_it_names() {
        let registry = PreviewScope::registry(["paint".to_owned()]).unwrap();
        let wider = PreviewScope::registry(["notepad".to_owned(), "paint".to_owned()]).unwrap();
        assert!(ensure_accepted_preview(&registry, &wider).is_ok());
        assert!(ensure_accepted_preview(&PreviewScope::Bundle, &PreviewScope::Bundle).is_ok());
        for (chat, accepted) in [
            (&registry, &PreviewScope::Bundle),
            (&PreviewScope::Bundle, &registry),
            (&PreviewScope::Bundle, &PreviewScope::Documentation),
        ] {
            let refusal = format!("{:#}", ensure_accepted_preview(chat, accepted).unwrap_err());
            assert!(refusal.contains(preview_description(chat)), "{refusal}");
            assert!(refusal.contains("run make check"), "{refusal}");
        }
        // A proof a Desktop route retained before the job gate still serves a
        // bundle preview.
        let legacy = PreviewScope::of_gate_selection(&GateSelection::Gate(
            GateScope::desktop(Vec::new()).unwrap(),
        ));
        assert!(ensure_accepted_preview(&PreviewScope::Bundle, &legacy).is_ok());
    }
}
