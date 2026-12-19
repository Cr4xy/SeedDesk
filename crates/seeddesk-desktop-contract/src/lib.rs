//! The desktop contract key this build was made with.
//!
//! The key's value type and wire form are the core's
//! (`seeddesk_core::desktop_contract::ContractKey`); this crate holds only the
//! key the build script derived from the checkout, so that nothing below the
//! programs presenting or checking it rebuilds when its inputs change.

use seeddesk_core::desktop_contract::ContractKey;
use std::sync::OnceLock;

pub fn current() -> ContractKey {
    static KEY: OnceLock<ContractKey> = OnceLock::new();
    *KEY.get_or_init(|| {
        ContractKey::parse(env!("SEEDDESK_DESKTOP_CONTRACT_KEY"))
            .expect("the build generated a canonical contract key")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compiled_key_has_its_one_wire_representation() {
        let key = current();
        let text = key.to_string();
        assert_eq!(text, env!("SEEDDESK_DESKTOP_CONTRACT_KEY"));
        assert_eq!(ContractKey::parse(&text).unwrap(), key);
    }
}
