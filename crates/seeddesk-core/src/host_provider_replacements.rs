//! Exact compiled restoration declarations. No host-profile parsing runs here.
include!(concat!(env!("OUT_DIR"), "/provider_replacements.rs"));

pub fn declared(provider: &str, replaced: &str) -> bool {
    DECLARED.contains(&(provider, replaced))
}

#[cfg(test)]
mod tests {
    #[test]
    fn compiled_pairs_match_the_complete_validated_declaration() {
        let text = include_str!("../../../config/host-requirements.json");
        let expected = crate::host_provider_source::replacements(text).unwrap();
        let compiled: std::collections::BTreeSet<_> = super::DECLARED
            .iter()
            .map(|(provider, replaced)| (provider.to_string(), replaced.to_string()))
            .collect();
        assert_eq!(super::DECLARED.len(), compiled.len());
        assert_eq!(compiled, expected);
        for (provider, replaced) in &compiled {
            assert!(super::declared(provider, replaced));
            assert!(!super::declared(provider, &format!("{replaced};command")));
        }
    }
}
