//! Compatible application API, backed by the network-independent toolkit.
//!
//! Existing imports remain valid. New applications name the fine-grained
//! shared crates they use, and the optional `seeddesk-app-network`, directly.
//! All types and macros are reexports of one canonical implementation.
//!
//! Legacy networking features keep the extension's exact public types:
//! ```
//! # #[cfg(feature = "http")]
//! # {
//! let _: Option<seeddesk_app_network::http::Client> =
//!     None::<seeddesk_app_commons::http::Client>;
//! let _: Option<seeddesk_app_network::web_picture::Shown> =
//!     None::<seeddesk_app_commons::web_picture::Shown>;
//! # }
//! # #[cfg(feature = "sign-in")]
//! # {
//! let _: Option<seeddesk_app_network::sign_in::Provider> =
//!     None::<seeddesk_app_commons::sign_in::Provider>;
//! # }
//! ```
#[cfg(feature = "sign-in")]
pub use seeddesk_app_network::sign_in;
#[cfg(feature = "http")]
pub use seeddesk_app_network::{http, web_picture};
pub use seeddesk_app_toolkit::*;

#[cfg(test)]
mod tests {
    #[test]
    fn legacy_imports_keep_canonical_toolkit_types_and_macro_locations() {
        let field: seeddesk_app_toolkit::field::Field = crate::field::Field::new("kept");
        let _: crate::field::Field = field;
        let location = crate::widget_source!(Definition);
        assert_eq!(location.file, crate::this_file!());
        assert!(location.file.ends_with("seeddesk-app-commons/src/lib.rs"));
    }
    #[cfg(feature = "http")]
    #[test]
    fn legacy_network_imports_are_the_extension_types() {
        let client: seeddesk_app_network::http::Client =
            crate::http::Client::new("compatibility-test");
        let _: crate::http::Client = client;
        let picture = seeddesk_app_network::web_picture::Shown::Loading;
        let _: crate::web_picture::Shown = picture;
    }
    #[cfg(feature = "sign-in")]
    #[test]
    fn legacy_sign_in_imports_keep_the_extension_type_identity() {
        assert_eq!(
            std::any::TypeId::of::<crate::sign_in::Provider>(),
            std::any::TypeId::of::<seeddesk_app_network::sign_in::Provider>()
        );
    }
}
