//! Generation-owned, data-only declarations for cooperation across private launches.
//!
//! A declaration names exact endpoints and native methods. It grants neither a
//! shared runtime directory nor access to another application's display or bus.

use std::collections::BTreeSet;

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

pub const COOPERATION_REGISTRY_VERSION: u32 = 1;
pub const REGISTRY_ENVIRONMENT: &str = "SEEDDESK_COOPERATION_REGISTRY";
pub const DISABLED_ENVIRONMENT: &str = "SEEDDESK_COOPERATION_DISABLED";
pub const MAX_REGISTRY_BYTES: u64 = 1024 * 1024;
pub const MAX_NATIVE_ROUTES: usize = 64;
pub const MAX_RUNTIME_ENDPOINTS: usize = 32;
/// Linux sockaddr_un has 108 pathname bytes, including its terminating NUL.
pub const MAX_SOCKET_PATH_BYTES: usize = 107;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CooperationRegistry {
    pub version: u32,
    pub native_routes: Vec<NativeRoute>,
    pub runtime_endpoints: Vec<RuntimeEndpoint>,
}

impl Default for CooperationRegistry {
    fn default() -> Self {
        Self {
            version: COOPERATION_REGISTRY_VERSION,
            native_routes: Vec::new(),
            runtime_endpoints: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeRoute {
    /// An exact well-known name. Prefix and wildcard matching are forbidden.
    pub service: String,
    pub object_path: String,
    /// The producer's exact profile identity; consumers never rewrite names.
    pub profile_key: String,
    pub interfaces: Vec<NativeInterface>,
    /// Pins the single registry app allowed to provide this service; otherwise any declaring launch
    /// owning the bus name may.
    /// Services receiving user typing must pin `provider` so another program cannot claim the name
    /// on its own bus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeInterface {
    pub name: String,
    pub methods: Vec<NativeMethod>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeMethod {
    pub member: String,
    pub input_signature: String,
    pub output_signature: String,
    /// Applies to the request only. Replies and callbacks carry no descriptors.
    pub fd_policy: FdPolicy,
    pub reverse_callback: Option<ReverseCallback>,
    /// An object this method's successful reply names, which only the caller
    /// it was returned to may then use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returned_object: Option<ReturnedObject>,
}

/// Producer-created object (e.g., input context) admitted only for the caller whose reply returned
/// its path.
/// Its methods carry no descriptors, callbacks, or further objects, and its signals reach only that
/// caller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReturnedObject {
    /// The reply argument carrying the object path.
    pub argument_index: u8,
    /// Every returned path lies strictly below this one.
    pub path_prefix: String,
    pub interfaces: Vec<NativeInterface>,
    pub signals: Vec<NativeSignal>,
    /// A method of one of `interfaces` whose successful reply ends the object.
    pub destructor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeSignal {
    pub interface: String,
    pub member: String,
    pub signature: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FdPolicy {
    None,
    /// GLib CommandLine's optional descriptor zero is standard input. Output
    /// returns through declared reverse methods, never extra stdio descriptors.
    Stdin,
}

impl FdPolicy {
    #[must_use]
    pub fn permits(self, count: usize) -> bool {
        match self {
            Self::None => count == 0,
            Self::Stdin => count <= 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReverseCallback {
    /// The input argument carrying the object path on the original sender.
    pub argument_index: u8,
    /// The exact supported callback path, reconfirmed in the request body.
    pub object_path: String,
    pub interface: String,
    pub methods: Vec<CallbackMethod>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallbackMethod {
    pub member: String,
    pub input_signature: String,
    pub output_signature: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeEndpoint {
    /// Only this subtree is mounted into an otherwise private runtime.
    pub relative_directory: String,
    /// Concrete socket leaves for path-length validation; no wildcard grant.
    pub socket_names: Vec<String>,
}

impl CooperationRegistry {
    /// Stable identity of the exact immutable declaration bytes. Replacing a
    /// worker without changing its declaration must not change its launch data.
    pub fn content_identity(&self) -> Result<String> {
        use sha2::{Digest, Sha256};
        self.validate()?;
        let bytes = serde_json::to_vec(self)?;
        ensure!(
            bytes.len() as u64 <= MAX_REGISTRY_BYTES,
            "application cooperation declaration exceeds its byte bound"
        );
        let mut digest = Sha256::new();
        digest.update(b"seeddesk-cooperation-declaration-v1\0");
        digest.update(&bytes);
        Ok(crate::digest::hex(digest.finalize()))
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.version == COOPERATION_REGISTRY_VERSION,
            "unsupported application cooperation declaration version"
        );
        ensure!(
            self.native_routes.len() <= MAX_NATIVE_ROUTES,
            "too many native cooperation routes"
        );
        ensure!(
            self.runtime_endpoints.len() <= MAX_RUNTIME_ENDPOINTS,
            "too many runtime cooperation endpoints"
        );
        let mut names = BTreeSet::new();
        for route in &self.native_routes {
            validate_bus_name(&route.service)?;
            ensure!(names.insert(&route.service), "repeated cooperation service");
            validate_object_path(&route.object_path)?;
            ensure!(
                !route.profile_key.is_empty()
                    && route.profile_key.len() <= 255
                    && !route.profile_key.chars().any(char::is_control),
                "invalid cooperation profile identity"
            );
            if let Some(provider) = &route.provider {
                crate::desktop_protocol::validate_identifier(provider, "cooperation provider")?;
            }
            validate_interfaces(&route.interfaces)?;
            let mut prefixes = Vec::new();
            for interface in &route.interfaces {
                for method in &interface.methods {
                    let input = validate_signature(&method.input_signature)?;
                    let output = validate_signature(&method.output_signature)?;
                    if let Some(object) = &method.returned_object {
                        ensure!(
                            method.fd_policy == FdPolicy::None && method.reverse_callback.is_none(),
                            "a method returning an object cannot also pass descriptors or callbacks"
                        );
                        ensure!(
                            output
                                .get(usize::from(object.argument_index))
                                .map(String::as_str)
                                == Some("o"),
                            "returned object argument must have object-path type"
                        );
                        object.validate(&route.object_path)?;
                        prefixes.push(object.path_prefix.as_str());
                    }
                    if method.fd_policy == FdPolicy::Stdin {
                        // This policy is the documented stdin transport, not
                        // an arbitrary descriptor-passing permission.
                        ensure!(
                            method.input_signature == "oaaya{sv}"
                                && method.output_signature == "i"
                                && method.reverse_callback.is_some(),
                            "stdin requires the command-line callback contract"
                        );
                    }
                    if let Some(callback) = &method.reverse_callback {
                        ensure!(
                            input
                                .get(usize::from(callback.argument_index))
                                .map(String::as_str)
                                == Some("o"),
                            "callback argument must have object-path type"
                        );
                        callback.validate()?;
                    }
                }
            }
            // A returned path must name exactly one object declaration.
            for (index, a) in prefixes.iter().enumerate() {
                for b in &prefixes[index + 1..] {
                    ensure!(
                        !path_within(a, b) && !path_within(b, a),
                        "overlapping returned object declarations"
                    );
                }
            }
        }
        let mut directories = BTreeSet::new();
        for endpoint in &self.runtime_endpoints {
            endpoint.validate()?;
            ensure!(
                directories.insert(&endpoint.relative_directory),
                "repeated runtime endpoint"
            );
        }
        // An ancestor mount would also expose every nested declaration; keep
        // each grant a disjoint subtree with no surprising overlap.
        for a in &directories {
            for b in &directories {
                ensure!(
                    a == b || !b.starts_with(&format!("{a}/")),
                    "overlapping runtime endpoint declarations"
                );
            }
        }
        Ok(())
    }
}

fn validate_interfaces(interfaces: &[NativeInterface]) -> Result<()> {
    ensure!(
        !interfaces.is_empty() && interfaces.len() <= 32,
        "invalid cooperation interface count"
    );
    let mut names = BTreeSet::new();
    for interface in interfaces {
        validate_interface(&interface.name)?;
        ensure!(
            names.insert(&interface.name),
            "repeated cooperation interface"
        );
        ensure!(
            !interface.methods.is_empty() && interface.methods.len() <= 64,
            "invalid cooperation method count"
        );
        let mut methods = BTreeSet::new();
        for method in &interface.methods {
            validate_member(&method.member)?;
            ensure!(
                methods.insert(&method.member),
                "repeated cooperation method"
            );
        }
    }
    Ok(())
}

#[must_use]
pub fn path_within(path: &str, ancestor: &str) -> bool {
    path == ancestor
        || ancestor == "/"
        || path
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
}

impl ReturnedObject {
    /// Whether `path` is one this declaration admits: a valid object path
    /// strictly below its prefix.
    #[must_use]
    pub fn admits(&self, path: &str) -> bool {
        path != self.path_prefix
            && path_within(path, &self.path_prefix)
            && validate_object_path(path).is_ok()
    }

    fn validate(&self, route_path: &str) -> Result<()> {
        validate_object_path(&self.path_prefix)?;
        ensure!(
            self.path_prefix != "/"
                && !path_within(route_path, &self.path_prefix)
                && !path_within(&self.path_prefix, route_path),
            "a returned object must lie apart from its route's object"
        );
        validate_interfaces(&self.interfaces)?;
        for method in self.interfaces.iter().flat_map(|i| &i.methods) {
            validate_signature(&method.input_signature)?;
            validate_signature(&method.output_signature)?;
            ensure!(
                method.fd_policy == FdPolicy::None
                    && method.reverse_callback.is_none()
                    && method.returned_object.is_none(),
                "a returned object's methods carry no descriptors, callbacks or objects"
            );
        }
        if let Some(destructor) = &self.destructor {
            ensure!(
                self.interfaces
                    .iter()
                    .flat_map(|i| &i.methods)
                    .any(|method| &method.member == destructor),
                "a returned object's destructor must be one of its methods"
            );
        }
        ensure!(self.signals.len() <= 64, "too many returned object signals");
        let mut signals = BTreeSet::new();
        for signal in &self.signals {
            validate_interface(&signal.interface)?;
            validate_member(&signal.member)?;
            validate_signature(&signal.signature)?;
            ensure!(
                signals.insert((&signal.interface, &signal.member)),
                "repeated returned object signal"
            );
        }
        Ok(())
    }
}

impl ReverseCallback {
    fn validate(&self) -> Result<()> {
        validate_object_path(&self.object_path)?;
        validate_interface(&self.interface)?;
        ensure!(
            !self.methods.is_empty() && self.methods.len() <= 16,
            "invalid reverse callback method count"
        );
        let mut methods = BTreeSet::new();
        for method in &self.methods {
            validate_member(&method.member)?;
            ensure!(
                methods.insert(&method.member),
                "repeated reverse callback method"
            );
            validate_signature(&method.input_signature)?;
            validate_signature(&method.output_signature)?;
        }
        Ok(())
    }
}

impl RuntimeEndpoint {
    pub fn validate(&self) -> Result<()> {
        validate_relative_directory(&self.relative_directory)?;
        ensure!(
            !self.socket_names.is_empty() && self.socket_names.len() <= 16,
            "invalid endpoint socket count"
        );
        let mut sockets = BTreeSet::new();
        for name in &self.socket_names {
            ensure!(safe_component(name), "invalid endpoint socket name");
            ensure!(sockets.insert(name), "repeated endpoint socket name");
            ensure!(
                crate::launches::MAX_RUNTIME_DIRECTORY_BYTES
                    + 1
                    + self.relative_directory.len()
                    + 1
                    + name.len()
                    <= MAX_SOCKET_PATH_BYTES,
                "declared socket exceeds the Unix pathname limit"
            );
        }
        Ok(())
    }
}

/// This grammar is also the complete allowed root mount target input. It
/// cannot name a runtime root, a bus, a display socket, or an ancestor.
pub fn validate_relative_directory(path: &str) -> Result<()> {
    ensure!(
        path.starts_with("app/") && path.len() <= 64,
        "runtime endpoint must lie below app/"
    );
    ensure!(
        path.split('/').count() == 2 && path.split('/').all(safe_component),
        "runtime endpoint contains an unsafe component"
    );
    Ok(())
}

fn safe_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn validate_member(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= 255
            && !value.as_bytes()[0].is_ascii_digit()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "invalid cooperation member"
    );
    Ok(())
}

fn validate_interface(value: &str) -> Result<()> {
    ensure!(
        value.len() <= 255 && value.contains('.'),
        "invalid cooperation interface"
    );
    for component in value.split('.') {
        validate_member(component)?;
    }
    Ok(())
}

fn validate_bus_name(value: &str) -> Result<()> {
    ensure!(
        value.len() <= 255 && value.contains('.'),
        "invalid cooperation service"
    );
    for component in value.split('.') {
        ensure!(
            !component.is_empty()
                && !component.as_bytes()[0].is_ascii_digit()
                && component
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
            "invalid cooperation service component"
        );
    }
    Ok(())
}

fn validate_object_path(value: &str) -> Result<()> {
    ensure!(
        value.starts_with('/') && value.len() <= 1024,
        "invalid cooperation object path"
    );
    if value != "/" {
        ensure!(
            value[1..].split('/').all(|part| !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')),
            "invalid cooperation object-path component"
        );
    }
    Ok(())
}

fn validate_signature(signature: &str) -> Result<Vec<String>> {
    ensure!(
        signature.len() <= 255,
        "cooperation signature exceeds D-Bus limit"
    );
    let parts = crate::dbus::split_signature(signature).context("invalid cooperation signature")?;
    if signature.contains('h') {
        bail!("cooperation signatures cannot declare arbitrary descriptor arguments");
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> CooperationRegistry {
        CooperationRegistry {
            runtime_endpoints: vec![RuntimeEndpoint {
                relative_directory: "app/org.example.Editor".into(),
                socket_names: vec!["native".into()],
            }],
            native_routes: vec![NativeRoute {
                service: "org.example.Editor".into(),
                object_path: "/org/example/Editor".into(),
                profile_key: "default".into(),
                interfaces: vec![NativeInterface {
                    name: "org.example.Commands".into(),
                    methods: vec![NativeMethod {
                        member: "Run".into(),
                        input_signature: "oaaya{sv}".into(),
                        output_signature: "i".into(),
                        fd_policy: FdPolicy::Stdin,
                        reverse_callback: Some(ReverseCallback {
                            argument_index: 0,
                            object_path: "/org/example/CommandLine".into(),
                            interface: "org.example.CommandLine".into(),
                            methods: vec![CallbackMethod {
                                member: "Print".into(),
                                input_signature: "s".into(),
                                output_signature: String::new(),
                            }],
                        }),
                        returned_object: None,
                    }],
                }],
                provider: None,
            }],
            ..CooperationRegistry::default()
        }
    }

    #[test]
    fn declaration_round_trip_keeps_exact_native_and_endpoint_contracts() {
        let original = registry();
        original.validate().unwrap();
        let copy: CooperationRegistry =
            serde_json::from_slice(&serde_json::to_vec(&original).unwrap()).unwrap();
        assert_eq!(copy, original);
        copy.validate().unwrap();
        let identity = original.content_identity().unwrap();
        assert_eq!(identity, copy.content_identity().unwrap());
        assert_eq!(identity.len(), 64);
        assert!(identity
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        let mut changed = copy.clone();
        changed.native_routes[0].profile_key = "another-profile".into();
        assert_ne!(identity, changed.content_identity().unwrap());
        changed.version = 0;
        assert!(changed.content_identity().is_err());
        assert!(FdPolicy::None.permits(0));
        assert!(!FdPolicy::None.permits(1));
        assert!(FdPolicy::Stdin.permits(0) && FdPolicy::Stdin.permits(1));
        assert!(!FdPolicy::Stdin.permits(2));
    }

    #[test]
    fn endpoint_grants_refuse_escape_overlap_and_overlong_native_socket() {
        for path in [
            "",
            "app",
            "/app/a",
            "app/../bus",
            "app/./a",
            "app//a",
            "bus/a",
            "app/a/",
            "app/a\\b",
        ] {
            assert!(validate_relative_directory(path).is_err(), "{path}");
        }
        let mut declaration = registry();
        declaration.runtime_endpoints.push(RuntimeEndpoint {
            relative_directory: "app/org.example.Editor/nested".into(),
            socket_names: vec!["socket".into()],
        });
        assert!(declaration.validate().is_err());
        declaration.runtime_endpoints.truncate(1);
        declaration.runtime_endpoints[0].socket_names = vec!["x".repeat(107)];
        assert!(declaration.validate().is_err());
    }

    #[test]
    fn native_grants_refuse_wildcards_wrong_callbacks_and_ambiguous_contracts() {
        let mut declaration = registry();
        declaration.version += 1;
        assert!(declaration.validate().is_err());
        declaration.version -= 1;
        declaration
            .native_routes
            .push(declaration.native_routes[0].clone());
        assert!(declaration.validate().is_err());
        declaration.native_routes.truncate(1);
        let route = &mut declaration.native_routes[0];
        route.service = "org.example.*".into();
        assert!(declaration.validate().is_err());
        declaration.native_routes[0].service = "org.example.Editor".into();
        for control in ['\t', '\r', '\u{0085}'] {
            declaration.native_routes[0].profile_key = format!("profile{control}");
            assert!(declaration.validate().is_err());
        }
        declaration.native_routes[0].profile_key = "default".into();
        declaration.native_routes[0].interfaces[0].methods[0]
            .reverse_callback
            .as_mut()
            .unwrap()
            .argument_index = 1;
        assert!(declaration.validate().is_err());
        assert!(validate_signature("a{sv").is_err());
        assert!(validate_signature("h").is_err());
    }

    fn method(member: &str, input: &str, output: &str) -> NativeMethod {
        NativeMethod {
            member: member.into(),
            input_signature: input.into(),
            output_signature: output.into(),
            fd_policy: FdPolicy::None,
            reverse_callback: None,
            returned_object: None,
        }
    }

    fn object_registry() -> CooperationRegistry {
        let mut create = method("CreateContext", "a(ss)", "oay");
        create.returned_object = Some(ReturnedObject {
            argument_index: 0,
            path_prefix: "/org/example/context".into(),
            interfaces: vec![NativeInterface {
                name: "org.example.Context".into(),
                methods: vec![method("Key", "u", "b"), method("Destroy", "", "")],
            }],
            signals: vec![NativeSignal {
                interface: "org.example.Context".into(),
                member: "Commit".into(),
                signature: "s".into(),
            }],
            destructor: Some("Destroy".into()),
        });
        CooperationRegistry {
            native_routes: vec![NativeRoute {
                service: "org.example.Engine".into(),
                object_path: "/org/example/engine".into(),
                profile_key: "org.example.Engine".into(),
                interfaces: vec![NativeInterface {
                    name: "org.example.Engine".into(),
                    methods: vec![create],
                }],
                provider: Some("input-method".into()),
            }],
            ..CooperationRegistry::default()
        }
    }

    /// A returned object is admitted only strictly below its own prefix, and
    /// a declaration without the new fields keeps its earlier exact bytes.
    #[test]
    fn returned_objects_and_providers_round_trip_and_admit_only_their_subtree() {
        let declaration = object_registry();
        declaration.validate().unwrap();
        let copy: CooperationRegistry =
            serde_json::from_slice(&serde_json::to_vec(&declaration).unwrap()).unwrap();
        assert_eq!(copy, declaration);
        let object = declaration.native_routes[0].interfaces[0].methods[0]
            .returned_object
            .as_ref()
            .unwrap();
        assert!(object.admits("/org/example/context/7"));
        assert!(object.admits("/org/example/context/7/child"));
        for path in [
            "/org/example/context",
            "/org/example/contexts/7",
            "/org/example",
            "/org/example/context/",
            "/org/example/context/a-b",
        ] {
            assert!(!object.admits(path), "{path}");
        }
        let plain = serde_json::to_string(&registry()).unwrap();
        assert!(!plain.contains("provider") && !plain.contains("returned_object"));
    }

    #[test]
    fn returned_object_and_provider_declarations_refuse_unsafe_shapes() {
        let mutate = |change: &dyn Fn(&mut CooperationRegistry)| {
            let mut declaration = object_registry();
            change(&mut declaration);
            declaration.validate()
        };
        fn object(declaration: &mut CooperationRegistry) -> &mut ReturnedObject {
            declaration.native_routes[0].interfaces[0].methods[0]
                .returned_object
                .as_mut()
                .unwrap()
        }
        assert!(mutate(&|d| d.native_routes[0].provider = Some("Input Method".into())).is_err());
        assert!(mutate(&|d| object(d).argument_index = 1).is_err());
        assert!(mutate(&|d| object(d).path_prefix = "/".into()).is_err());
        assert!(mutate(&|d| object(d).path_prefix = "/org/example/engine/c".into()).is_err());
        assert!(mutate(&|d| object(d).path_prefix = "/org".into()).is_err());
        assert!(mutate(&|d| object(d).destructor = Some("Missing".into())).is_err());
        assert!(mutate(&|d| object(d).signals[0].signature = "h".into()).is_err());
        assert!(mutate(&|d| {
            let signal = object(d).signals[0].clone();
            object(d).signals.push(signal);
        })
        .is_err());
        assert!(mutate(&|d| {
            object(d).interfaces[0].methods[0].returned_object = Some(object(d).clone());
        })
        .is_err());
        assert!(mutate(&|d| {
            d.native_routes[0].interfaces[0].methods[0].fd_policy = FdPolicy::Stdin;
        })
        .is_err());
        assert!(mutate(&|d| {
            let mut second = d.native_routes[0].interfaces[0].methods[0].clone();
            second.member = "CreateOther".into();
            second.returned_object.as_mut().unwrap().path_prefix =
                "/org/example/context/nested".into();
            d.native_routes[0].interfaces[0].methods.push(second);
        })
        .is_err());
    }
}
