//! The deliberately supported 802.1X profile subset. No authentication is implemented here.
use crate::{dbus_util, nm, service_locale::DeferredText};
use seeddesk_app_services::dbus::Value;
use std::path::Path;

const CA_MSG: &str = "Choose a readable CA certificate file.";
const CLIENT_CERT_MSG: &str = "Choose a readable client certificate file.";
const PRIVATE_KEY_MSG: &str = "Choose a readable private key file.";

fn msg(key: &'static str) -> DeferredText {
    crate::service_locale::deferred(key, &[])
}

fn err(key: &'static str) -> Result<(), DeferredText> {
    Err(msg(key))
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(pub String);
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Method {
    #[default]
    Peap,
    Ttls,
    Tls,
}
impl Method {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Peap => "peap",
            Self::Ttls => "ttls",
            Self::Tls => "tls",
        }
    }

    pub const fn inners(self) -> &'static [&'static str] {
        match self {
            Self::Peap => &["MSCHAPv2", "GTC"],
            Self::Ttls => &["PAP", "CHAP", "MSCHAP", "MSCHAPv2", "EAP-MSCHAPv2"],
            Self::Tls => &[],
        }
    }

    pub(crate) const fn secret_key(self) -> &'static str {
        match self {
            Self::Tls => "private-key-password",
            Self::Peap | Self::Ttls => "password",
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trust {
    #[default]
    Unspecified,
    System,
    File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OriginalSecretFlags {
    flags: u32,
    secret_key: &'static str,
    method: Method,
    inner: Option<usize>,
    unencrypted_key: bool,
    remember: bool,
}

/// Contains no passwords; GetSettings never supplies them to the editor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub method: Option<Method>,
    pub inner: Option<usize>,
    pub identity: String,
    pub anonymous: String,
    pub trust: Trust,
    pub ca: String,
    pub domain: String,
    pub suffix: bool,
    pub client_cert: String,
    pub private_key: String,
    pub unencrypted_key: bool,
    pub remember: bool,
    /// Accepted flags survive edits only while their authentication and retention policy matches.
    pub original_secret_flags: Option<OriginalSecretFlags>,
}
impl Config {
    pub fn secret_key(&self) -> &'static str {
        self.method.map_or("password", Method::secret_key)
    }
    fn secret_flags(&self) -> u32 {
        if let Some(original) = self.original_secret_flags {
            if original.secret_key == self.secret_key()
                && Some(original.method) == self.method
                && original.inner == self.inner
                && original.unencrypted_key == self.unencrypted_key
                && original.remember == self.remember
            {
                return original.flags;
            }
        }
        if self.unencrypted_key {
            4
        } else if self.remember {
            0
        } else {
            2
        }
    }
    fn validate_form(&self) -> Result<(), DeferredText> {
        let method = self
            .method
            .ok_or_else(|| msg("Choose the EAP method supplied by your organisation."))?;
        if self.identity.trim().is_empty() {
            return err("Enter the account identity supplied by your organisation.");
        }
        if self.identity.contains('\0') || self.anonymous.contains('\0') {
            return err("An identity cannot contain a zero character.");
        }
        match (method, self.inner) {
            (Method::Tls, None) => {}
            (Method::Peap | Method::Ttls, Some(i)) if i < method.inners().len() => {}
            _ => {
                return err("Choose an inner authentication method for PEAP or TTLS; TLS has none.")
            }
        }
        match self.trust {
            Trust::Unspecified => {
                return err("Choose your organisation's CA file or explicitly select system trust.")
            }
            Trust::System if !self.ca.is_empty() => {
                return err("Choose either system trust or a CA file, not both.")
            }
            Trust::File => validate_path_syntax(&self.ca, CA_MSG)?,
            Trust::System => {}
        }
        validate_domains(&self.domain)?;
        if method == Method::Tls {
            if !self.anonymous.is_empty() {
                return err("Anonymous identity applies to PEAP and TTLS, not TLS.");
            }
            validate_path_syntax(&self.client_cert, CLIENT_CERT_MSG)?;
            validate_path_syntax(&self.private_key, PRIVATE_KEY_MSG)?;
        } else if !self.client_cert.is_empty()
            || !self.private_key.is_empty()
            || self.unencrypted_key
        {
            return err("Client certificates and private keys apply only to TLS in this window.");
        }
        Ok(())
    }
    pub fn validate(&self) -> Result<(), DeferredText> {
        self.validate_form()?;
        if self.trust == Trust::File {
            validate_path(&self.ca, CA_MSG)?;
        }
        if self.method == Some(Method::Tls) {
            validate_path(&self.client_cert, CLIENT_CERT_MSG)?;
            validate_path(&self.private_key, PRIVATE_KEY_MSG)?;
        }
        Ok(())
    }
    /// Pure submission checks: the window must never open or stat certificate paths.
    pub fn validate_submission(&self, secret: &Secret) -> Result<(), DeferredText> {
        self.validate_form()?;
        if secret.0.is_empty() && !(self.method == Some(Method::Tls) && self.unencrypted_key) {
            return err(if self.method == Some(Method::Tls) {
                "Enter the private key passphrase, or explicitly select an unencrypted key."
            } else {
                "Enter your account password."
            });
        }
        if self.unencrypted_key && !secret.0.is_empty() {
            return err("An unencrypted key must not have a passphrase.");
        }
        Ok(())
    }
    pub fn section(&self, secret: &Secret) -> Result<Value, crate::service_locale::DeferredText> {
        self.validate_submission(secret)?;
        self.validate()?;
        let method = self.method.expect("validated method");
        let mut entries = vec![
            ("eap".into(), strings(&[method.name()])),
            ("identity".into(), Value::Str(self.identity.clone())),
            (
                "system-ca-certs".into(),
                Value::Bool(self.trust == Trust::System),
            ),
            (
                if self.suffix {
                    "domain-suffix-match"
                } else {
                    "domain-match"
                }
                .into(),
                Value::Str(self.domain.clone()),
            ),
            (
                format!("{}-flags", self.secret_key()),
                Value::U32(self.secret_flags()),
            ),
        ];
        if !secret.0.is_empty() {
            entries.push((self.secret_key().into(), Value::Str(secret.0.clone())));
        }
        if self.trust == Trust::File {
            entries.push(("ca-cert".into(), cert_path(&self.ca)));
        }
        if method == Method::Tls {
            entries.push(("client-cert".into(), cert_path(&self.client_cert)));
            entries.push(("private-key".into(), cert_path(&self.private_key)));
        } else {
            let inner = method.inners()[self.inner.expect("validated inner")];
            let (property, value) = if inner == "EAP-MSCHAPv2" {
                ("phase2-autheap", "mschapv2".into())
            } else {
                ("phase2-auth", inner.to_lowercase())
            };
            entries.push((property.into(), Value::Str(value)));
            if !self.anonymous.is_empty() {
                entries.push((
                    "anonymous-identity".into(),
                    Value::Str(self.anonymous.clone()),
                ));
            }
        }
        Ok(Value::options(entries))
    }
    pub fn from_settings(settings: &Value) -> Result<Self, DeferredText> {
        let unsupported = || {
            msg("This saved profile uses enterprise options this editor cannot preserve. It can still be connected unchanged.")
        };
        let section = settings.entry("802-1x").ok_or_else(unsupported)?;
        let method = match nm::strings(section, "eap").as_slice() {
            [m] if m == "peap" => Method::Peap,
            [m] if m == "ttls" => Method::Ttls,
            [m] if m == "tls" => Method::Tls,
            _ => return Err(unsupported()),
        };
        // Do not erase extra authentication constraints or silently reinterpret unfamiliar profiles.
        let allowed = [
            "eap",
            "identity",
            "anonymous-identity",
            "system-ca-certs",
            "ca-cert",
            "domain-match",
            "domain-suffix-match",
            "phase2-auth",
            "phase2-autheap",
            "client-cert",
            "private-key",
            "password-flags",
            "private-key-password-flags",
        ];
        for entry in section.as_items().unwrap_or_default() {
            if let Value::DictEntry(key, _) = entry {
                if !allowed.contains(&key.as_str().unwrap_or_default()) {
                    return Err(unsupported());
                }
            }
        }
        let auth = nm::text(section, "phase2-auth");
        let autheap = nm::text(section, "phase2-autheap");
        let inner = if method == Method::Tls {
            if !auth.is_empty() || !autheap.is_empty() {
                return Err(unsupported());
            }
            None
        } else if auth.is_empty() && autheap == "mschapv2" && method == Method::Ttls {
            Some(4)
        } else if autheap.is_empty() {
            Some(
                method
                    .inners()
                    .iter()
                    .position(|s| s.to_lowercase() == auth)
                    .ok_or_else(unsupported)?,
            )
        } else {
            return Err(unsupported());
        };
        let exact = nm::text(section, "domain-match");
        let suffix = nm::text(section, "domain-suffix-match");
        if !exact.is_empty() && !suffix.is_empty() {
            return Err(unsupported());
        }
        let ca = read_path(section, "ca-cert")?;
        let system = nm::flag(section, "system-ca-certs").unwrap_or(false);
        if system && !ca.is_empty() {
            return Err(unsupported());
        }
        let secret_key = method.secret_key();
        let flags = nm::number(section, &format!("{secret_key}-flags"));
        if ![0, 2, 4].contains(&flags) {
            return Err(unsupported());
        }
        let flags = u32::try_from(flags).expect("validated secret flags");
        let unencrypted_key = flags == 4 && method == Method::Tls;
        let remember = flags == 0;
        Ok(Self {
            method: Some(method),
            inner,
            identity: nm::text(section, "identity"),
            anonymous: nm::text(section, "anonymous-identity"),
            trust: if system {
                Trust::System
            } else if !ca.is_empty() {
                Trust::File
            } else {
                Trust::Unspecified
            },
            ca,
            domain: if exact.is_empty() {
                suffix.clone()
            } else {
                exact
            },
            suffix: !suffix.is_empty(),
            client_cert: read_path(section, "client-cert")?,
            private_key: read_path(section, "private-key")?,
            unencrypted_key,
            remember,
            original_secret_flags: Some(OriginalSecretFlags {
                flags,
                secret_key,
                method,
                inner,
                unencrypted_key,
                remember,
            }),
        })
    }
}
fn validate_path_syntax(path: &str, message: &'static str) -> Result<(), DeferredText> {
    if !Path::new(path).is_absolute() || path.contains('\0') {
        return err(message);
    }
    Ok(())
}
fn validate_path(path: &str, message: &'static str) -> Result<(), DeferredText> {
    validate_path_syntax(path, message)?;
    // This runs on the network bus worker. A stalled filesystem can still
    // hold that single worker; cancelling the form remains immediate locally.
    dbus_util::open_regular_file(Path::new(path))
        .map(|_| ())
        .map_err(|_| msg(message))
}
fn validate_domains(domains: &str) -> Result<(), DeferredText> {
    if domains.len() > 2048
        || domains.split(';').any(|domain| {
            domain.len() > 253
                || !domain.contains('.')
                || domain.parse::<std::net::IpAddr>().is_ok()
                || domain
                    .split('.')
                    .any(|label| !dbus_util::valid_dns_label(label))
        })
    {
        return err("Enter the authentication server's DNS name or domain from your organisation (no URL or wildcard; separate alternatives with semicolons).");
    }
    Ok(())
}
pub fn strings(items: &[&str]) -> Value {
    dbus_util::str_array(items.iter().copied())
}
fn cert_path(path: &str) -> Value {
    Value::bytes(format!("file://{path}\0").as_bytes())
}
fn read_path(section: &Value, name: &str) -> Result<String, DeferredText> {
    let bytes = nm::bytes(section, name);
    if bytes.is_empty() {
        return Ok(String::new());
    }
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|s| s.strip_prefix("file://"))
        .and_then(|s| s.strip_suffix('\0'))
        .filter(|s| s.starts_with('/') && !s.contains('\0'))
        .map(str::to_owned)
        .ok_or_else(|| {
            msg("This editor supports certificate files; this saved profile uses a different certificate source.")
        })
}
/// Replace one section/property without disturbing unknown IP, proxy or connection settings.
pub fn replace(map: &mut Value, name: &str, value: Value, variant: bool) {
    let Value::Array { items, .. } = map else {
        return;
    };
    items.retain(|entry| !matches!(entry, Value::DictEntry(key, _) if key.as_str() == Some(name)));
    items.push(Value::DictEntry(
        Box::new(Value::Str(name.into())),
        Box::new(if variant {
            Value::Variant(Box::new(value))
        } else {
            value
        }),
    ));
}
pub fn profile(
    name: &str,
    ssid: &[u8],
    config: &Config,
    secret: &Secret,
) -> Result<Value, DeferredText> {
    let mut settings = nm::wireless_connection(name, ssid, crate::model::Security::Open, "");
    replace(
        &mut settings,
        "802-11-wireless-security",
        dbus_util::props([("key-mgmt", Value::Str("wpa-eap".into()))]),
        false,
    );
    replace(&mut settings, "802-1x", config.section(secret)?, false);
    assert!(settings.entry("connection").is_some(), "connection section");
    dbus_util::update_section_props(
        &mut settings,
        "connection",
        [("autoconnect", Value::Bool(config.remember))],
    );
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved_password_config(method: Method, inner: usize, flags: u32) -> Config {
        let config = Config {
            method: Some(method),
            inner: Some(inner),
            identity: "account@example.test".into(),
            trust: Trust::System,
            domain: "radius.example.test".into(),
            ..Default::default()
        };
        let mut section = config.section(&Secret("password".into())).unwrap();
        replace(&mut section, "password-flags", Value::U32(flags), true);
        // GetSettings supplies policy, never the password used to construct the fixture.
        if let Value::Array { items, .. } = &mut section {
            items.retain(|entry| {
                !matches!(entry, Value::DictEntry(key, _) if key.as_str() == Some("password"))
            });
        }
        Config::from_settings(&Value::options([("802-1x".into(), section)])).unwrap()
    }

    #[test]
    fn accepted_password_flags_round_trip_through_unrelated_edits() {
        for method in [Method::Peap, Method::Ttls] {
            for inner in 0..method.inners().len() {
                for flags in [0, 2, 4] {
                    let loaded = saved_password_config(method, inner, flags);
                    let mut edited = loaded.clone();
                    edited.identity = "changed@example.test".into();
                    edited.anonymous = "anonymous@example.test".into();
                    edited.domain = "changed.example.test".into();
                    let section = edited
                        .section(&Secret("re-entered password".into()))
                        .unwrap();
                    assert_eq!(nm::number(&section, "password-flags"), u64::from(flags));
                    assert_eq!(nm::text(&section, "identity"), "changed@example.test");
                    assert_eq!(nm::text(&section, "password"), "re-entered password");
                    assert!(edited.validate_submission(&Secret::default()).is_err());
                }
            }
        }
    }

    #[test]
    fn changed_password_policy_uses_explicit_choices() {
        let secret = Secret("re-entered password".into());
        for method in [Method::Peap, Method::Ttls] {
            let loaded = saved_password_config(method, 0, 4);
            let mut remember = loaded.clone();
            remember.remember = true;
            assert_eq!(
                nm::number(&remember.section(&secret).unwrap(), "password-flags"),
                0
            );

            let mut changed_method = loaded.clone();
            changed_method.method = Some(if method == Method::Peap {
                Method::Ttls
            } else {
                Method::Peap
            });
            assert_eq!(
                nm::number(&changed_method.section(&secret).unwrap(), "password-flags"),
                2
            );

            let mut changed_inner = loaded;
            changed_inner.inner = Some(1);
            assert_eq!(
                nm::number(&changed_inner.section(&secret).unwrap(), "password-flags"),
                2
            );

            let mut forget = saved_password_config(method, 0, 0);
            forget.remember = false;
            assert_eq!(
                nm::number(&forget.section(&secret).unwrap(), "password-flags"),
                2
            );
        }
    }

    #[test]
    fn changed_secret_key_and_key_retention_use_explicit_choices() {
        let directory =
            seeddesk_app_services::test_support::Directory::new("enterprise-secret-flags");
        directory.write("client.pem", b"certificate fixture");
        directory.write("key.pem", b"key fixture");
        let mut config = saved_password_config(Method::Peap, 0, 4);
        config.method = Some(Method::Tls);
        config.inner = None;
        config.client_cert = directory.join("client.pem").to_str().unwrap().into();
        config.private_key = directory.join("key.pem").to_str().unwrap().into();
        let secret = Secret("key passphrase".into());
        let section = config.section(&secret).unwrap();
        assert_eq!(nm::number(&section, "private-key-password-flags"), 2);
        assert!(section.entry("password-flags").is_none());
        assert_eq!(nm::text(&section, "private-key-password"), secret.0);

        config.unencrypted_key = true;
        let section = config.section(&Secret::default()).unwrap();
        assert_eq!(nm::number(&section, "private-key-password-flags"), 4);
        assert!(section.entry("private-key-password").is_none());
        let mut loaded =
            Config::from_settings(&Value::options([("802-1x".into(), section)])).unwrap();
        loaded.unencrypted_key = false;
        let section = loaded.section(&secret).unwrap();
        assert_eq!(nm::number(&section, "private-key-password-flags"), 2);
    }
}
