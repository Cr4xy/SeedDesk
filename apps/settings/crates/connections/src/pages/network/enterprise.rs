//! Settings presentation of native network values.
pub use seeddesk_app_network_manager::enterprise::*;

pub trait MethodPresentation {
    fn label(self) -> &'static str;
}
impl MethodPresentation for Method {
    fn label(self) -> &'static str {
        match self {
            Self::Peap => "PEAP",
            Self::Ttls => "TTLS",
            Self::Tls => crate::service_locale::text("TLS (client certificate)"),
        }
    }
}
