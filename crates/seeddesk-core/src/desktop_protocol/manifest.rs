use super::*;

/// 16 GiB disk-fill sanity guard (not a size budget) sized well above any legitimate build since
/// every app carries the shared toolkit; copies stream through fixed buffers so this bound is never
/// allocated.
pub const MAX_GENERATION_ARTIFACT_BYTES: u64 = 16 * 1024 * 1024 * 1024;
pub const MAX_GENERATION_BUNDLE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// 128-byte cap because a build identity is a short source-revision and build-shape token rather
/// than a description; every reader must enforce this exact limit via [`validate_build_identity`].
pub const MAX_BUILD_IDENTITY_BYTES: usize = 128;
/// The only controller desktop-side workflows may use for publication and
/// broker control. Resolve this default through the verified account layout.
pub const TRUSTED_CONTROLLER_PATH: &str = crate::locations::TRUSTED_CONTROLLER_PATH;
/// Exit code 3 signals deterministic rejection of the examined candidate bundle's content, letting
/// the merge manager distinguish bundle rejection from environment or transport failures.
pub const CONTROLLER_BUNDLE_REJECTION_EXIT_CODE: i32 = 3;
/// Domain separator for the content address shared by publisher and receipts.
pub const GENERATION_BUNDLE_HASH_DOMAIN: &[u8] = b"seeddesk-generation-bundle-v1\0";
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenerationManifest {
    pub contract_key: crate::desktop_contract::ContractKey,
    pub api_version: u32,
    pub state_schema: u32,
    pub build_id: String,
    pub policy: DesktopPolicy,
    pub input_interest: InputInterest,
    /// A recovery entry point in this same generation executable. The broker
    /// runs it on a replacement worker after a failed exchange; the generation
    /// owns whether recovery is possible and which saved policy to restore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_arguments: Option<Vec<String>>,
    /// The generation's prelude for every native repository application.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_application_launcher: Option<ApplicationLauncher>,
    /// Generation-owned env merged by the broker with its catalog entry on launch (letting
    /// hot-reloaded generations set session presentation); repository apps come from the broker
    /// catalog and cannot be repeated in [`Self::applications`].
    pub repository_application_environment: BTreeMap<String, ApplicationValue>,
    pub applications: Vec<ApplicationSpec>,
    /// Accepted bundled images whose broker-spawned launch root may register
    /// the original clean service domain it creates before starting a client.
    /// This role never follows an application label or a descendant's image.
    #[serde(default)]
    pub service_relay_launcher_artifacts: Vec<String>,
}

/// Data-only per-launch locale vars allowed for declared launchers (select no executable, loader,
/// path, config, or bus); excluded from the daemon's clean activation env while unknown runtime
/// vars remain blocked.
pub const SERVICE_RELAY_LAUNCHER_DATA_ENVIRONMENT: &[(&str, &str)] = &[
    ("SEEDDESK_LOCALE_PREFERENCES", "locale-preferences"),
    ("SEEDDESK_LANGUAGE", "locale-language"),
    ("SEEDDESK_REGION", "locale-region"),
    ("SEEDDESK_FIRST_WEEKDAY", "locale-first-weekday"),
    ("LANGUAGE", "locale-language"),
    ("LC_MESSAGES", "locale-messages"),
    ("LC_TIME", "locale-formats"),
    ("LC_NUMERIC", "locale-formats"),
    ("LC_MONETARY", "locale-formats"),
    ("LC_MEASUREMENT", "locale-formats"),
];

fn service_relay_launcher_environment_value(name: &str, value: &ApplicationValue) -> bool {
    match value {
        ApplicationValue::OptionalLaunchParameter {
            name: parameter,
            prefix,
            suffix,
        } => {
            prefix.is_empty()
                && suffix.is_empty()
                && (SERVICE_RELAY_LAUNCHER_DATA_ENVIRONMENT.contains(&(name, parameter.as_str()))
                    // Opaque request tickets are application data, excluded
                    // from the clean daemon activation environment as well.
                    || (name, parameter.as_str()) == ("SEEDDESK_DESKTOP_REQUEST", "desktop-request")
                    // This slot only disables application cooperation; it
                    // selects no executable or daemon activation setting.
                    || (name, parameter.as_str())
                        == ("SEEDDESK_COOPERATION_DISABLED", "cooperation_disabled")
                    // What one launch was asked for (SeedTerm marks a tab
                    // opened for an agent): application data, which selects
                    // no executable or daemon activation setting either.
                    || (name, parameter.as_str()) == ("SEEDDESK_LAUNCH_PURPOSE", "launch-purpose"))
        }
        ApplicationValue::LaunchParameter { .. } => false,
        _ => true,
    }
}

pub fn validate_service_relay_launchers(manifest: &GenerationManifest) -> Result<()> {
    anyhow::ensure!(
        manifest.service_relay_launcher_artifacts.len() <= MAX_APPLICATIONS,
        "generation declares too many service relay launcher images"
    );
    for launcher in manifest
        .applications
        .iter()
        .filter_map(|app| app.launcher.as_ref())
        .chain(manifest.repository_application_launcher.iter())
    {
        validate_application_launcher(launcher)?;
        let ApplicationSource::Bundled { artifact } = &launcher.source else {
            unreachable!("validated bundled launcher")
        };
        anyhow::ensure!(
            manifest.service_relay_launcher_artifacts.contains(artifact),
            "application launcher has no accepted service relay launcher role"
        );
        anyhow::ensure!(
            manifest
                .applications
                .iter()
                .any(|application| application.launcher.is_none()
                    && matches!(&application.source,
            ApplicationSource::Bundled { artifact: primary } if primary == artifact)),
            "application launcher is not a direct primary bundled registry image"
        );
    }
    let mut seen = std::collections::BTreeSet::new();
    for artifact in &manifest.service_relay_launcher_artifacts {
        validate_identifier(artifact, "service relay launcher artifact")?;
        anyhow::ensure!(
            seen.insert(artifact),
            "service relay launcher image is repeated"
        );
        anyhow::ensure!(
            manifest.applications.iter().any(|application| matches!(
                &application.source,
                ApplicationSource::Bundled { artifact: declared } if declared == artifact
            )),
            "service relay launcher image is not a bundled registry image"
        );
        // Accepted source declares the launch recipe so runtime parameters never pick the trusted
        // launcher's loader or execution domain; per-launch locale data is app-only and omitted
        // from the daemon's cleared activation env.
        anyhow::ensure!(
            manifest
                .applications
                .iter()
                .filter(|application| matches!(
                    application.launch_source(),
                    ApplicationSource::Bundled { artifact: declared } if declared == artifact
                ))
                .all(|application| application
                    .environment
                    .iter()
                    .all(|(name, value)| service_relay_launcher_environment_value(name, value))),
            "service relay launcher environment contains an execution-affecting runtime parameter"
        );
    }
    if manifest
        .repository_application_launcher
        .as_ref()
        .is_some_and(|launcher| {
            matches!(&launcher.source, ApplicationSource::Bundled { artifact }
            if manifest.service_relay_launcher_artifacts.contains(artifact))
        })
    {
        anyhow::ensure!(
            manifest
                .repository_application_environment
                .iter()
                .all(|(name, value)| service_relay_launcher_environment_value(name, value)),
            "repository launcher environment contains an execution-affecting runtime parameter"
        );
    }
    Ok(())
}

pub fn is_service_relay_launcher(
    manifest: &GenerationManifest,
    application: &ApplicationSpec,
) -> bool {
    matches!(application.launch_source(), ApplicationSource::Bundled { artifact }
        if manifest.service_relay_launcher_artifacts.contains(artifact))
}

pub fn validate_generation_recovery(arguments: &Option<Vec<String>>) -> Result<()> {
    if let Some(arguments) = arguments {
        anyhow::ensure!(
            !arguments.is_empty() && arguments.len() <= 8,
            "generation recovery must declare between one and eight arguments"
        );
        anyhow::ensure!(
            arguments.iter().all(|argument| !argument.is_empty()
                && argument.len() <= 256
                && !argument.contains('\0')),
            "generation recovery arguments must be nonempty, bounded and contain no NUL"
        );
    }
    Ok(())
}

/// Single canonical build-identity validator enforced across manifests, repository catalogs, probed
/// executables, and controllers so no trust boundary can accept or widen an identity that another
/// component refuses.
pub fn validate_build_identity(build_id: &str) -> Result<()> {
    if build_id.is_empty()
        || build_id.len() > MAX_BUILD_IDENTITY_BYTES
        || !build_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        bail!("build identity {build_id:?} is invalid");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opt_param(name: &str, prefix: &str, suffix: &str) -> ApplicationValue {
        ApplicationValue::OptionalLaunchParameter {
            name: name.into(),
            prefix: prefix.into(),
            suffix: suffix.into(),
        }
    }

    fn req_param(name: &str) -> ApplicationValue {
        ApplicationValue::LaunchParameter {
            name: name.into(),
            prefix: String::new(),
            suffix: String::new(),
        }
    }

    #[track_caller]
    fn assert_rejects_bad_env_variants(name: &str, parameter: &str, prefix: &str, suffix: &str) {
        for bad in [
            opt_param("foreign", "", ""),
            opt_param(parameter, prefix, ""),
            opt_param(parameter, "", suffix),
            req_param(parameter),
        ] {
            assert!(
                !service_relay_launcher_environment_value(name, &bad),
                "{name}: {bad:?}"
            );
        }
    }

    #[test]
    fn service_relay_launcher_roles_name_only_accepted_bundled_images() {
        let mut manifest = GenerationManifest {
            contract_key: crate::desktop_contract::ContractKey::from_digest([0; 32]),
            repository_application_launcher: None,
            api_version: DESKTOP_API_VERSION,
            state_schema: DESKTOP_STATE_SCHEMA,
            build_id: "launcher-contract".into(),
            policy: DesktopPolicy::default(),
            input_interest: InputInterest::default(),
            recovery_arguments: None,
            repository_application_environment: BTreeMap::new(),
            applications: vec![ApplicationSpec {
                launcher: None,
                id: "launcher".into(),
                source: ApplicationSource::Bundled {
                    artifact: "trusted-launcher".into(),
                },
                arguments: Vec::new(),
                working_directory: ApplicationWorkingDirectory::SessionHome,
                environment: BTreeMap::new(),
                display_server: ApplicationDisplayServer::Wayland,
                background: None,
            }],
            service_relay_launcher_artifacts: vec!["trusted-launcher".into()],
        };
        assert!(validate_service_relay_launchers(&manifest).is_ok());
        assert!(is_service_relay_launcher(
            &manifest,
            &manifest.applications[0]
        ));
        let mut legacy = serde_json::to_value(&manifest).unwrap();
        assert!(legacy.get("repository_application_launcher").is_none());
        legacy
            .as_object_mut()
            .unwrap()
            .remove("service_relay_launcher_artifacts");
        let legacy = serde_json::from_value::<GenerationManifest>(legacy).unwrap();
        assert!(legacy.repository_application_launcher.is_none());
        assert!(legacy.service_relay_launcher_artifacts.is_empty());
        for artifacts in [
            vec!["unknown".into()],
            vec!["../escape".into()],
            vec!["trusted-launcher".into(), "trusted-launcher".into()],
            vec!["trusted-launcher".into(); MAX_APPLICATIONS + 1],
        ] {
            manifest.service_relay_launcher_artifacts = artifacts;
            assert!(validate_service_relay_launchers(&manifest).is_err());
        }
        manifest.service_relay_launcher_artifacts = vec!["trusted-launcher".into()];
        for (name, parameter) in SERVICE_RELAY_LAUNCHER_DATA_ENVIRONMENT {
            manifest.applications[0]
                .environment
                .insert((*name).into(), opt_param(parameter, "", ""));
        }
        assert!(validate_service_relay_launchers(&manifest).is_ok());
        for (name, parameter) in SERVICE_RELAY_LAUNCHER_DATA_ENVIRONMENT {
            assert_rejects_bad_env_variants(name, parameter, "extra", "extra");
        }
        for name in [
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "LD_AUDIT",
            "GLIBC_TUNABLES",
            "GCONV_PATH",
            "LOCPATH",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "SEEDDESK_LOCALE_UNKNOWN",
            "PATH",
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_DIRS",
            "DBUS_SESSION_BUS_ADDRESS",
            "SEEDDESK_RUNTIME_LAYOUT",
            "UNKNOWN_VARIABLE",
        ] {
            for value in [req_param("runtime"), opt_param("runtime", "", "")] {
                manifest.applications[0]
                    .environment
                    .insert(name.into(), value);
                assert!(
                    validate_service_relay_launchers(&manifest).is_err(),
                    "{name}"
                );
                manifest.applications[0].environment.remove(name);
            }
        }
        let ticket = opt_param("desktop-request", "", "");
        assert!(service_relay_launcher_environment_value(
            "SEEDDESK_DESKTOP_REQUEST",
            &ticket
        ));
        assert_rejects_bad_env_variants(
            "SEEDDESK_DESKTOP_REQUEST",
            "desktop-request",
            "prefix",
            "suffix",
        );
        let cooperation_disabled = opt_param("cooperation_disabled", "", "");
        assert!(service_relay_launcher_environment_value(
            "SEEDDESK_COOPERATION_DISABLED",
            &cooperation_disabled
        ));
        assert_rejects_bad_env_variants(
            "SEEDDESK_COOPERATION_DISABLED",
            "cooperation_disabled",
            "prefix",
            "suffix",
        );
        manifest.applications[0].environment.clear();
        let mut wrapped = manifest.applications[0].clone();
        wrapped.id = "native".into();
        wrapped.source = ApplicationSource::Bundled {
            artifact: "native".into(),
        };
        wrapped.launcher = Some(ApplicationLauncher {
            source: manifest.applications[0].source.clone(),
            arguments: vec!["--".into()],
        });
        manifest.repository_application_launcher = wrapped.launcher.clone();
        manifest
            .repository_application_environment
            .insert("SEEDDESK_DESKTOP_REQUEST".into(), ticket);
        manifest.applications.push(wrapped);
        manifest.repository_application_environment.insert(
            "SEEDDESK_COOPERATION_DISABLED".into(),
            cooperation_disabled.clone(),
        );
        manifest.applications[1]
            .environment
            .insert("SEEDDESK_COOPERATION_DISABLED".into(), cooperation_disabled);
        assert!(validate_service_relay_launchers(&manifest).is_ok());
        manifest
            .repository_application_environment
            .insert("LD_PRELOAD".into(), opt_param("loader", "", ""));
        assert!(validate_service_relay_launchers(&manifest).is_err());
        manifest
            .repository_application_environment
            .remove("LD_PRELOAD");
        manifest.repository_application_launcher = None;
        assert!(validate_application_registry(&manifest.applications).is_ok());
        assert!(validate_service_relay_launchers(&manifest).is_ok());
        manifest.applications[0].launcher = manifest.applications[1].launcher.clone();
        assert!(validate_application_registry(&manifest.applications).is_err());
        assert!(validate_service_relay_launchers(&manifest).is_err());
        manifest.applications[0].launcher = None;
        manifest.applications[1]
            .environment
            .insert("LD_PRELOAD".into(), opt_param("loader", "", ""));
        assert!(validate_service_relay_launchers(&manifest).is_err());
        manifest.applications[1].environment.clear();
        manifest.service_relay_launcher_artifacts.clear();
        assert!(validate_service_relay_launchers(&manifest).is_err());
        manifest
            .service_relay_launcher_artifacts
            .push("trusted-launcher".into());
        manifest.applications.pop();
        manifest.applications[0].source = ApplicationSource::System {
            executable: "/bin/tool".into(),
        };
        assert!(validate_service_relay_launchers(&manifest).is_err());
    }
}
