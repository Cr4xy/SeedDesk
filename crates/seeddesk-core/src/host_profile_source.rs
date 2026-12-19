//! Pure host-profile schema and validation, shared by account runtime and build scripts.

use crate::native_packages::Backend;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Deserializer};
use std::collections::{BTreeMap, BTreeSet};

fn present_value<'de, D, T>(deserializer: D) -> std::result::Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Install,
    Development,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    #[serde(default)]
    pub need_id: String,
    pub name: String,
    pub tier: Tier,
    #[serde(rename = "for")]
    pub purpose: String,
    #[serde(default)]
    pub alternatives: Vec<String>,
    #[serde(default)]
    pub replaces: Vec<String>,
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub native_dependency: Option<String>,
    #[serde(default, deserialize_with = "present_value")]
    pub minimum_version: Option<String>,
    #[serde(skip)]
    pub gap: Option<String>,
    #[serde(skip)]
    pub not_applicable: Option<String>,
}

impl Package {
    pub(crate) fn satisfied(&self, installed: &BTreeSet<String>) -> bool {
        self.not_applicable.is_some()
            || (self.gap.is_none()
                && std::iter::once(&self.name)
                    .chain(&self.alternatives)
                    .any(|name| installed.contains(name)))
    }
}

fn identifier(id: &str, profile: bool) -> bool {
    !id.is_empty()
        && id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || (profile && b == b'.')
        })
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && (profile || id.split('-').all(|part| !part.is_empty()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Need {
    id: String,
    tier: Tier,
    #[serde(rename = "for")]
    purpose: String,
    #[serde(default, deserialize_with = "present_value")]
    minimum_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapping {
    #[serde(default, deserialize_with = "present_value")]
    name: Option<String>,
    #[serde(default, deserialize_with = "present_value")]
    minimum_version: Option<String>,
    #[serde(default, deserialize_with = "present_value")]
    alternatives: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present_value")]
    replaces: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present_value")]
    native_dependency: Option<String>,
    #[serde(default, rename = "for", deserialize_with = "present_value")]
    purpose: Option<String>,
    #[serde(default, deserialize_with = "present_value")]
    gap: Option<String>,
    #[serde(default, deserialize_with = "present_value")]
    not_applicable: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DistributionMatch {
    id: String,
    #[serde(default, deserialize_with = "present_value")]
    version_id: Option<String>,
    #[serde(default, deserialize_with = "present_value")]
    version_id_prefix: Option<String>,
    #[serde(default, deserialize_with = "present_value")]
    id_like: Option<String>,
    #[serde(default, deserialize_with = "present_value")]
    ubuntu_codename: Option<String>,
}

impl DistributionMatch {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.id.trim().is_empty(),
            "a distribution match needs an id"
        );
        for value in [
            &self.version_id,
            &self.version_id_prefix,
            &self.id_like,
            &self.ubuntu_codename,
        ]
        .into_iter()
        .flatten()
        {
            ensure!(
                !value.trim().is_empty(),
                "a distribution match has an empty value"
            );
        }
        ensure!(
            self.version_id.is_none() || self.version_id_prefix.is_none(),
            "a distribution match declares two version rules"
        );
        Ok(())
    }

    fn matches(&self, os: &BTreeMap<String, String>) -> bool {
        os.get("ID") == Some(&self.id)
            && self
                .version_id
                .as_ref()
                .is_none_or(|v| os.get("VERSION_ID") == Some(v))
            && self.version_id_prefix.as_ref().is_none_or(|v| {
                os.get("VERSION_ID")
                    .is_some_and(|found| found.split('.').next() == Some(v.as_str()))
            })
            && self.id_like.as_ref().is_none_or(|v| {
                os.get("ID_LIKE")
                    .is_some_and(|found| found.split_whitespace().any(|part| part == v))
            })
            && self
                .ubuntu_codename
                .as_ref()
                .is_none_or(|v| os.get("UBUNTU_CODENAME") == Some(v))
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capability {
    pub available: bool,
    #[serde(default, deserialize_with = "present_value")]
    pub reason: Option<String>,
}

/// The os-release field that names an undeclared release's base release.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReleaseField {
    VersionId,
    UbuntuCodename,
}

impl ReleaseField {
    fn key(self) -> &'static str {
        match self {
            Self::VersionId => "VERSION_ID",
            Self::UbuntuCodename => "UBUNTU_CODENAME",
        }
    }
}

/// Exact family membership: an os-release ID and, optionally, an ID_LIKE token.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FamilyRule {
    id: String,
    #[serde(default, deserialize_with = "present_value")]
    id_like: Option<String>,
    #[serde(default, deserialize_with = "present_value")]
    release_from: Option<ReleaseField>,
}

impl FamilyRule {
    fn member(&self, os: &BTreeMap<String, String>) -> bool {
        os.get("ID") == Some(&self.id)
            && self.id_like.as_ref().is_none_or(|v| {
                os.get("ID_LIKE")
                    .is_some_and(|found| found.split_whitespace().any(|part| part == v))
            })
    }

    fn admits(&self, rule: &DistributionMatch) -> bool {
        rule.id == self.id
            && self
                .id_like
                .as_ref()
                .is_none_or(|v| rule.id_like.as_ref() == Some(v))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    id: String,
    validated: bool,
    matches: Vec<DistributionMatch>,
    #[serde(default, deserialize_with = "present_value")]
    packages: Option<BTreeMap<String, Mapping>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    unlock_pam_policy: String,
    id: String,
    backend: Backend,
    family: Vec<FamilyRule>,
    releases: Vec<Release>,
    packages: BTreeMap<String, Mapping>,
    test_environment: Vec<String>,
    #[serde(default)]
    capabilities: BTreeMap<String, Capability>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    #[serde(default, rename = "about", deserialize_with = "present_value")]
    _about: Option<String>,
    needs: Vec<Need>,
    profiles: Vec<Profile>,
}

pub struct Requirements {
    pub unlock_pam_policy: String,
    /// The release identity: a declared release's id, or `<family>-<release>`
    /// for a release of a known family that SeedDesk has not validated.
    pub id: String,
    pub family: String,
    pub validated: bool,
    pub backend: Backend,
    pub packages: Vec<Package>,
    #[allow(dead_code)] // Profile support declarations for the harness capability layer.
    pub capabilities: BTreeMap<String, Capability>,
}

impl Requirements {
    /// Primary native providers for named needs, in requested order.
    /// An explicit gap is an error; non-applicable needs will contribute no name.
    pub fn names_for_needs(&self, needs: &[&str]) -> Result<Vec<&str>> {
        let mut names = Vec::new();
        for id in needs {
            let package = self
                .packages
                .iter()
                .find(|p| p.need_id == *id)
                .with_context(|| format!("host profile {} has no need {id}", self.id))?;
            ensure!(
                package.gap.is_none(),
                "host need {id} is unavailable: {}",
                package.gap.as_deref().unwrap_or_default()
            );
            if package.not_applicable.is_none() && !names.contains(&package.name.as_str()) {
                names.push(package.name.as_str());
            }
        }
        Ok(names)
    }
}

struct ValidatedRelease {
    requirements: Requirements,
    matches: Vec<DistributionMatch>,
}

struct ValidatedFamily {
    rules: Vec<FamilyRule>,
    /// What an undeclared release of this family resolves to.
    base: Requirements,
    releases: Vec<ValidatedRelease>,
}

fn validate_document(text: &str) -> Result<Vec<ValidatedFamily>> {
    let document: Document =
        serde_json::from_str(text).context("read the declared host profiles")?;
    ensure!(document.schema == 3, "host profiles must declare schema 3");
    ensure!(
        !document.needs.is_empty() && !document.profiles.is_empty(),
        "host profiles and needs must not be empty"
    );
    let mut need_ids = BTreeSet::new();
    for need in &document.needs {
        ensure!(
            identifier(&need.id, false) && need_ids.insert(need.id.as_str()),
            "invalid or repeated need id"
        );
        ensure!(
            !need.purpose.trim().is_empty(),
            "a host need must say what it is for"
        );
        if let Some(minimum) = &need.minimum_version {
            ensure!(!minimum.is_empty(), "invalid minimum_version");
        }
    }
    let mut profile_ids = BTreeSet::new();
    let mut release_ids = BTreeSet::new();
    let mut members = BTreeSet::new();
    let mut validated = Vec::new();
    for profile in document.profiles {
        ensure!(
            identifier(&profile.id, true) && profile_ids.insert(profile.id.clone()),
            "invalid or repeated profile id"
        );
        ensure!(
            valid_pam_policy_path(&profile.unlock_pam_policy),
            "unlock_pam_policy must be a repository-relative config/pam/... path"
        );
        ensure!(
            !profile.family.is_empty() && !profile.releases.is_empty(),
            "a host profile must declare its family and releases"
        );
        for rule in &profile.family {
            ensure!(
                !rule.id.trim().is_empty()
                    && rule.id_like.as_ref().is_none_or(|v| !v.trim().is_empty())
                    && members.insert(rule.id.clone()),
                "invalid family rule, or a distribution in more than one family"
            );
        }
        ensure!(
            profile
                .packages
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>()
                == need_ids,
            "host profile {} must map every need exactly once",
            profile.id
        );
        for (name, capability) in &profile.capabilities {
            ensure!(identifier(name, false), "invalid capability id");
            ensure!(
                if capability.available {
                    capability.reason.is_none()
                } else {
                    capability
                        .reason
                        .as_ref()
                        .is_some_and(|reason| !reason.trim().is_empty())
                },
                "an unavailable capability must say why; an available one has no reason"
            );
        }
        let capabilities = profile.capabilities;
        let requirements = |id: &str, validated: bool, packages: Vec<Package>| Requirements {
            unlock_pam_policy: profile.unlock_pam_policy.clone(),
            id: id.to_owned(),
            family: profile.id.clone(),
            validated,
            backend: profile.backend,
            packages,
            capabilities: capabilities.clone(),
        };
        let base = resolve(
            &document.needs,
            profile.backend,
            |need| &profile.packages[need],
            &profile.test_environment,
        )?;
        let mut releases = Vec::new();
        for release in profile.releases {
            ensure!(
                identifier(&release.id, true) && release_ids.insert(release.id.clone()),
                "invalid or repeated release id"
            );
            ensure!(
                !release.matches.is_empty(),
                "a release must declare distribution matches"
            );
            for rule in &release.matches {
                rule.validate()?;
                ensure!(
                    profile.family.iter().any(|family| family.admits(rule)),
                    "release {} matches a distribution outside its family",
                    release.id
                );
            }
            ensure!(
                release.packages.as_ref().is_none_or(|overrides| {
                    !overrides.is_empty()
                        && overrides
                            .keys()
                            .all(|need| need_ids.contains(need.as_str()))
                }),
                "release {} overrides must map known needs",
                release.id
            );
            let overrides = release.packages.unwrap_or_default();
            let packages = resolve(
                &document.needs,
                profile.backend,
                |need| overrides.get(need).unwrap_or(&profile.packages[need]),
                &profile.test_environment,
            )?;
            releases.push(ValidatedRelease {
                requirements: requirements(&release.id, release.validated, packages),
                matches: release.matches,
            });
        }
        validated.push(ValidatedFamily {
            base: requirements(&profile.id, false, base),
            rules: profile.family,
            releases,
        });
    }
    Ok(validated)
}

fn resolve<'a>(
    needs: &[Need],
    backend: Backend,
    mapping_for: impl Fn(&str) -> &'a Mapping,
    test_environment: &[String],
) -> Result<Vec<Package>> {
    let mut packages = Vec::new();
    let mut declared = BTreeSet::new();
    let mut minima: BTreeMap<String, String> = BTreeMap::new();
    for need in needs {
        let mapping = mapping_for(&need.id);
        if let Some(gap) = &mapping.gap {
            ensure!(
                !gap.trim().is_empty()
                    && mapping.name.is_none()
                    && mapping.minimum_version.is_none()
                    && mapping.alternatives.is_none()
                    && mapping.replaces.is_none()
                    && mapping.native_dependency.is_none()
                    && mapping.purpose.is_none()
                    && mapping.not_applicable.is_none(),
                "a profile gap must contain only its non-empty reason"
            );
            packages.push(Package {
                need_id: need.id.clone(),
                name: need.id.clone(),
                tier: need.tier,
                purpose: need.purpose.clone(),
                alternatives: Vec::new(),
                replaces: Vec::new(),
                native_dependency: None,
                minimum_version: None,
                gap: Some(gap.clone()),
                not_applicable: None,
            });
            continue;
        }
        if let Some(reason) = &mapping.not_applicable {
            ensure!(
                !reason.trim().is_empty()
                    && mapping.name.is_none()
                    && mapping.minimum_version.is_none()
                    && mapping.alternatives.is_none()
                    && mapping.replaces.is_none()
                    && mapping.native_dependency.is_none()
                    && mapping.purpose.is_none(),
                "a not_applicable mapping must contain only its non-empty reason"
            );
            packages.push(Package {
                need_id: need.id.clone(),
                name: need.id.clone(),
                tier: need.tier,
                purpose: need.purpose.clone(),
                alternatives: Vec::new(),
                replaces: Vec::new(),
                native_dependency: None,
                minimum_version: None,
                gap: None,
                not_applicable: Some(reason.clone()),
            });
            continue;
        }
        let minimum = mapping
            .minimum_version
            .as_ref()
            .or(need.minimum_version.as_ref());
        if let Some(minimum) = minimum {
            ensure!(
                backend.valid_version(minimum),
                "invalid native minimum_version"
            );
        }
        let name = mapping
            .name
            .as_ref()
            .context("a package mapping needs a name or an explicit gap")?;
        let alternatives = mapping.alternatives.clone().unwrap_or_default();
        ensure!(
            mapping
                .native_dependency
                .as_ref()
                .is_none_or(|name| backend.valid_name(name)),
            "invalid native dependency name"
        );
        let mut names = BTreeSet::new();
        for name in std::iter::once(name).chain(&alternatives) {
            ensure!(
                backend.valid_name(name) && names.insert(name),
                "invalid or repeated native package name"
            );
            declared.insert(name.clone());
            if let Some(minimum) = minimum {
                if let Some(old) = minima.insert(name.clone(), minimum.clone()) {
                    ensure!(
                        &old == minimum,
                        "package {name} has conflicting minimum versions"
                    );
                }
            }
        }
        let replaces = mapping.replaces.clone().unwrap_or_default();
        let mut conflicts = BTreeSet::new();
        ensure!(
            replaces
                .iter()
                .all(|p| backend.valid_name(p) && !names.contains(p) && conflicts.insert(p))
                && (replaces.is_empty() || backend == Backend::Dpkg),
            "invalid, repeated or unsupported replacement package"
        );
        let purpose = mapping.purpose.as_ref().unwrap_or(&need.purpose);
        ensure!(
            !purpose.trim().is_empty(),
            "a package mapping must say what it is for"
        );
        packages.push(Package {
            need_id: need.id.clone(),
            name: name.clone(),
            tier: need.tier,
            purpose: purpose.clone(),
            alternatives,
            replaces,
            native_dependency: mapping.native_dependency.clone(),
            minimum_version: minimum.cloned(),
            gap: None,
            not_applicable: None,
        });
    }
    let mut environment = BTreeSet::new();
    for name in test_environment {
        ensure!(
            declared.contains(name) && environment.insert(name),
            "test_environment names an unmapped or repeated package"
        );
    }
    Ok(packages)
}

fn valid_pam_policy_path(path: &str) -> bool {
    let parts: Vec<_> = path.split('/').collect();
    parts.len() >= 3
        && parts[..2] == ["config", "pam"]
        && parts[2..].iter().all(|part| {
            part.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        })
}

/// Validate every production profile and return each declared release,
/// without reading or selecting any host.
pub fn all_profiles(text: &str) -> Result<Vec<Requirements>> {
    Ok(validate_document(text)?
        .into_iter()
        .flat_map(|family| family.releases)
        .map(|release| release.requirements)
        .collect())
}

/// Every package resolution the document can select: each declared release,
/// and each family's mapping for the releases it does not declare.
#[allow(dead_code)] // The build-time provider generator and its tests use it.
pub fn all_resolutions(text: &str) -> Result<Vec<Requirements>> {
    Ok(validate_document(text)?
        .into_iter()
        .flat_map(|family| {
            std::iter::once(family.base).chain(
                family
                    .releases
                    .into_iter()
                    .map(|release| release.requirements),
            )
        })
        .collect())
}

/// Validate the whole document, then select one release for injected identity:
/// exact family membership, then a declared release, else an undeclared release
/// the family can name, which resolves to the family's mapping unvalidated.
pub fn parse_profiles(text: &str, os: &BTreeMap<String, String>) -> Result<Requirements> {
    let found = format!(
        "ID={:?}, ID_LIKE={:?}, VERSION_ID={:?}, UBUNTU_CODENAME={:?}",
        os.get("ID"),
        os.get("ID_LIKE"),
        os.get("VERSION_ID"),
        os.get("UBUNTU_CODENAME")
    );
    let families = validate_document(text)?;
    let declared: BTreeSet<String> = families
        .iter()
        .flat_map(|family| &family.releases)
        .map(|release| release.requirements.id.clone())
        .collect();
    let mut candidates: Vec<_> = families
        .into_iter()
        .filter_map(|family| {
            let release_from = family
                .rules
                .iter()
                .find(|rule| rule.member(os))?
                .release_from;
            Some((family, release_from))
        })
        .collect();
    ensure!(candidates.len() == 1, "host distribution {}: {found}. Add or correct a profile in config/host-requirements.json; see docs/agents/reference/HOST_DISTRIBUTIONS.md", if candidates.is_empty() { "unsupported" } else { "belongs to more than one distribution family" });
    let (family, release_from) = candidates.remove(0);
    let family_id = family.base.family.clone();
    let mut releases: Vec<_> = family
        .releases
        .into_iter()
        .filter(|release| release.matches.iter().any(|rule| rule.matches(os)))
        .map(|release| release.requirements)
        .collect();
    ensure!(releases.len() <= 1, "host distribution matches more than one {family_id} release: {found}. Correct the releases in config/host-requirements.json; see docs/agents/reference/HOST_DISTRIBUTIONS.md");
    if let Some(release) = releases.pop() {
        return Ok(release);
    }
    let value = release_from
        .and_then(|field| os.get(field.key()))
        .filter(|value| !value.is_empty());
    let id = value.map(|value| format!("{family_id}-{value}"));
    let Some(id) = id.filter(|id| identifier(id, true) && !declared.contains(id)) else {
        anyhow::bail!("host distribution release unsupported: {found}. The {family_id} profile cannot identify this release; add it to config/host-requirements.json; see docs/agents/reference/HOST_DISTRIBUTIONS.md");
    };
    let mut base = family.base;
    base.id = id;
    base.validated = false;
    Ok(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn document(backend: &str, minimum: Value) -> Value {
        json!({"schema": 3,
        "needs": [{"id": "sandbox", "tier": "install", "for": "sandbox inputs", "minimum_version": "0.10.0"}],
        "profiles": [{"id": "fixture", "backend": backend,
            "unlock_pam_policy": "config/pam/seeddesk-unlock",
            "family": [{"id": "fixture", "release_from": "version_id"}],
            "packages": {"sandbox": {"name": "bubblewrap", "alternatives": ["bwrap-alternative"], "minimum_version": minimum}},
            "test_environment": [],
            "releases": [
                {"id": "fixture-1", "validated": true, "matches": [{"id": "fixture", "version_id": "1"}]},
                {"id": "fixture-2", "validated": false, "matches": [{"id": "fixture", "version_id": "2"}],
                 "packages": {"sandbox": {"name": "bubblewrap"}}}
            ]},
            {"id": "other", "backend": backend,
             "unlock_pam_policy": "config/pam/seeddesk-unlock",
             "family": [{"id": "other"}], "test_environment": [],
             "packages": {"sandbox": {"name": "bubblewrap"}},
             "releases": [{"id": "other", "validated": true, "matches": [{"id": "other"}]}]}
        ]})
    }

    #[test]
    fn native_mapping_minimum_overrides_only_its_profile_and_falls_back_to_the_need() {
        for (backend, minimum) in [
            ("dpkg", "0.9.0-1ubuntu0.1"),
            ("pacman", "1:0.9_rc1-2"),
            ("dnf", "1:0.9^git-2.fc42"),
        ] {
            let mut source = document(backend, json!(minimum));
            let resolved = all_resolutions(&source.to_string()).unwrap();
            let minima: Vec<_> = resolved
                .iter()
                .map(|r| r.packages[0].minimum_version.as_deref())
                .collect();
            assert_eq!(
                minima,
                [
                    Some(minimum),
                    Some(minimum),
                    Some("0.10.0"),
                    Some("0.10.0"),
                    Some("0.10.0")
                ],
                "{backend}"
            );
            assert_eq!(resolved[0].packages[0].alternatives, ["bwrap-alternative"]);
            source["needs"][0]
                .as_object_mut()
                .unwrap()
                .remove("minimum_version");
            let resolved = all_resolutions(&source.to_string()).unwrap();
            assert_eq!(
                resolved[0].packages[0].minimum_version.as_deref(),
                Some(minimum)
            );
            assert!(resolved[2].packages[0].minimum_version.is_none());
        }
    }

    #[test]
    fn native_mapping_minimum_rejects_invalid_values_and_non_package_mappings() {
        for (backend, invalid) in [
            ("dpkg", "v0.9"),
            ("pacman", "0.9/bad"),
            ("dnf", "0.9-1-extra"),
        ] {
            for minimum in [
                Value::Null,
                json!(false),
                json!(3),
                json!(""),
                json!("0.9 extra"),
                json!("0.9\n"),
                json!(invalid),
            ] {
                let source = document(backend, minimum.clone());
                assert!(
                    all_resolutions(&source.to_string()).is_err(),
                    "{backend}: {minimum}"
                );
            }
            for kind in ["gap", "not_applicable"] {
                let mut source = document(backend, json!("0.9"));
                source["profiles"][0]["packages"]["sandbox"] = json!({"minimum_version": "0.9"});
                source["profiles"][0]["packages"]["sandbox"][kind] = json!("not available");
                assert!(
                    all_resolutions(&source.to_string()).is_err(),
                    "{backend}: {kind}"
                );
            }
        }
    }

    #[test]
    fn conflicting_effective_native_minima_are_rejected() {
        let mut source = document("dpkg", json!("0.9.0-1ubuntu0.1"));
        source["needs"].as_array_mut().unwrap().push(json!({"id": "second", "tier": "install", "for": "same provider", "minimum_version": "0.10.0"}));
        for profile in source["profiles"].as_array_mut().unwrap() {
            profile["packages"]["second"] = json!({"name": "bubblewrap"});
        }
        assert!(all_resolutions(&source.to_string()).is_err());
    }
}
