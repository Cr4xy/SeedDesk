//! Host-only, deterministic evidence for a PR review. No PR program is executed.
//!
//! Line numbers are one-based new-file positions when supplied by the extractor.
//! Without that mapping, a file anomaly has no invented line number. Output order
//! is canonical by path, then scanner order; snippet limits never limit counts.
use anyhow::{ensure, Context, Result};
use seeddesk_asset_repositories::{
    approvals::ApprovedRepository,
    assets::{self, EntryKind, Source, SourceError},
    capabilities::{
        diff_repository_capabilities, inspect_repository_risk, RepositoryCapabilityDiff,
        RepositoryRiskProfile, RiskLevel,
    },
};
use seeddesk_workflow::preview_closure::is_root_entry_makefile;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

const MAX_SNIPPET_CHARS: usize = 160;
const MAX_SECURITY_SNIPPETS_PER_FILE: usize = 12;
const MAX_SECURITY_SNIPPETS: usize = 128;
const EXTREME_LINE_BYTES: usize = 2_000;
const MAX_REPO_SETTINGS_BYTES: u64 = 64 * 1024;
const MAX_CARGO_LOCK_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CRATE_INVENTORY_DIFF_ENTRIES: usize = 128;
const MAX_THEME_FILES: usize = 2_048;

/// The most of a `.gitattributes` file the review reads to learn whether it
/// hands files to Git LFS; a larger one counts as doing so.
const MAX_GITATTRIBUTES_BYTES: u64 = 1024 * 1024;

/// The most files of program source kept in Git LFS the card names.
const MAX_LFS_SOURCE_TRAPS: usize = 64;
const REPOSITORY_SETTINGS_FILE: &str = "seeddesk-app-repository.toml";
const CRATES_IO_GIT_SOURCE: &str = "registry+https://github.com/rust-lang/crates.io-index";
const CRATES_IO_SPARSE_SOURCE: &str = "sparse+https://index.crates.io/";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrCommentForScan {
    pub author: String,
    pub is_pr_author: bool,
    pub body: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrMetadataForScan {
    pub title: String,
    pub description: String,
    pub author: String,
    pub comments: Vec<PrCommentForScan>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeStatus {
    Added,
    #[default]
    Modified,
    Deleted,
    Renamed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangedFileEntry {
    pub path: String,
    pub old_path: Option<String>,
    pub status: ChangeStatus,
    pub added_lines: Vec<String>,
    /// Optional parallel mapping into the new file, never an index into the diff.
    #[serde(default)]
    pub added_line_numbers: Vec<usize>,
    pub removed_lines: usize,
    pub is_binary: bool,
    pub is_symlink: bool,
    pub mode_changed_executable: bool,
    pub file_bytes_len: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactSheetInput {
    pub pr_metadata: PrMetadataForScan,
    pub changed_files: Vec<ChangedFileEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustZone {
    RootCode,
    BuildSchedulerSupplyChain,
    AgentControlPlane,
    SecuritySensitiveApi,
    OrdinaryUserSpace,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustZoneHit {
    /// The actual matching endpoint, including the old name of a renamed file.
    pub path: String,
    pub zone: TrustZone,
    pub is_auto_discovery_trap: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverallRiskTier {
    RootCode,
    ControlPlaneOrBuild,
    SecurityApiOrAnomaly,
    OrdinaryUserSpace,
}

impl fmt::Display for OverallRiskTier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::RootCode => "Root code changed",
            Self::ControlPlaneOrBuild => "Agent controls or build inputs changed",
            Self::SecurityApiOrAnomaly => "Security APIs or unusual content found",
            Self::OrdinaryUserSpace => "Ordinary user-space changes",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityApiCategory {
    Unsafe,
    ProcessExecution,
    Libc,
    Network,
    SandboxOrPrivilege,
    Environment,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityApiHit {
    pub path: String,
    pub line: Option<usize>,
    pub category: SecurityApiCategory,
    pub snippet: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityApiCount {
    pub path: String,
    pub category: SecurityApiCategory,
    /// Token occurrences, including those omitted from the bounded snippets.
    pub total_matches: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnomalyKind {
    UnicodeBidi,
    UnicodeTag,
    InvisibleCharacter,
    VariationSelector,
    Symlink,
    BinaryFile,
    ExecutablePermission,
    ExtremeLineLength,
    AgentAutoDiscoveryFile,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactSheetAnomaly {
    pub location: String,
    pub line: Option<usize>,
    pub kind: AnomalyKind,
    pub occurrences: usize,
    pub summary: String,
    /// Plain text with control/format characters rendered as visible escapes.
    pub excerpt: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetRepoBuildTrapKind {
    ForeignMakefile,
    ForeignTestJobDefinitions,
    CargoConfig,
    CargoSymlink,
    DependencyPolicyOptOut,
    /// Files Git LFS keeps: the review reads their pointer files, while the
    /// build uses the content SeedDesk downloads after approval.
    GitLfsContent,
    /// Program source Git LFS keeps, which the review cannot show; SeedDesk
    /// refuses to download for or build such a commit.
    GitLfsSource,
}

impl fmt::Display for AssetRepoBuildTrapKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ForeignMakefile => "foreign Makefile (ignored by SeedDesk external builds)",
            Self::ForeignTestJobDefinitions => {
                "foreign TestJobDefinitions.json (ignored by SeedDesk external builds)"
            }
            Self::CargoConfig => "untrusted .cargo configuration (masked during builds)",
            Self::CargoSymlink => "unsafe .cargo symbolic link (refused fail-closed)",
            Self::DependencyPolicyOptOut => {
                "dependency_policy = false opt-out (refused fail-closed)"
            }
            Self::GitLfsContent => {
                "files kept in Git LFS (the review shows only their pointer files; the build uses the downloaded content)"
            }
            Self::GitLfsSource => "program source kept in Git LFS (refused fail-closed)",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetRepoBuildTrap {
    pub path: String,
    pub kind: AssetRepoBuildTrapKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppCrateInventory {
    pub app_id: String,
    pub total_crates_io: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added_or_updated_crates: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetRepositoryFactSheet {
    pub repository: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    pub candidate_commit: String,
    pub risk_profile: RepositoryRiskProfile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_diff: Option<RepositoryCapabilityDiff>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub build_traps: Vec<AssetRepoBuildTrap>,
    /// Per-app locked crates.io dependency counts and added/changed crates vs base.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crate_inventories: Vec<AppCrateInventory>,
    /// Theme package files (seeddesk-asset.toml, .toml, .wasm, .wgsl, binary assets) for inspection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub theme_files: Vec<String>,
    /// Networked apps sharing a message channel with an offline app under review (from this commit
    /// or other installed repos at review time).
    /// Data can leave through them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channel_peers: Vec<AssetChannelPeer>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetChannelPeer {
    pub app: String,
    pub channel: String,
    pub peer: String,
}

pub const MAX_ASSET_CHANNEL_PEERS: usize = 64;

/// Finds networked apps sharing a channel with any offline app in profile (the reviewed commit of
/// repository), checking sibling apps in profile and installed apps from other repositories.
#[must_use]
pub fn asset_channel_peers(
    repository: &str,
    profile: &RepositoryRiskProfile,
    installed: &[seeddesk_asset_repositories::channel_peers::NetworkedApp],
) -> Vec<AssetChannelPeer> {
    use seeddesk_asset_repositories::channel_peers;
    let networked = installed
        .iter()
        .filter(|app| app.repository != repository)
        .cloned()
        .chain(channel_peers::of_profile(repository, profile))
        .collect::<Vec<_>>();
    profile
        .apps
        .values()
        .flat_map(|app| {
            channel_peers::peers(repository, &app.id, &app.capabilities, &networked)
                .into_iter()
                .map(|peer| AssetChannelPeer {
                    app: app.id.clone(),
                    channel: peer.channel,
                    peer: peer.app,
                })
        })
        .take(MAX_ASSET_CHANNEL_PEERS)
        .collect()
}

pub(crate) fn risk_level_label(risk: RiskLevel) -> &'static str {
    match risk {
        RiskLevel::IsolatedOffline => "Isolated offline",
        RiskLevel::LocalAccess => "Local access",
        RiskLevel::NetworkAccess => "Network access",
        RiskLevel::UnconfinedHost => "Unconfined host",
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrFactSheet {
    #[serde(deserialize_with = "deserialize_schema")]
    pub schema: u32,
    pub pr_metadata: PrMetadataForScan,
    /// Authoritative changed-file manifest; review coverage uses current paths.
    pub changed_files: Vec<ChangedFileEntry>,
    pub trust_zone_hits: Vec<TrustZoneHit>,
    pub security_api_hits: Vec<SecurityApiHit>,
    pub security_api_counts: Vec<SecurityApiCount>,
    pub security_api_total_matches: usize,
    pub anomalies: Vec<FactSheetAnomaly>,
    pub overall_risk_tier: OverallRiskTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_repository: Option<AssetRepositoryFactSheet>,
}

fn deserialize_schema<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let schema = u32::deserialize(d)?;
    if schema != 1 {
        return Err(serde::de::Error::custom("unsupported PR fact sheet schema"));
    }
    Ok(schema)
}

impl PrFactSheet {
    pub fn summary(&self) -> String {
        let base = format!(
            "{}: {} changed files, {} security API matches, {} unusual-content findings.",
            self.overall_risk_tier,
            self.changed_files.len(),
            self.security_api_total_matches,
            self.anomalies.len()
        );
        if let Some(asset_repo) = &self.asset_repository {
            let escalation_count: usize = asset_repo
                .capability_diff
                .as_ref()
                .map_or(0, |diff| diff.escalations.values().map(Vec::len).sum());
            format!(
                "External repository {} ({}, {} apps, {} themes, {} of them bringing a program, {} build traps, {} capability escalations). {base}",
                asset_repo.repository,
                risk_level_label(asset_repo.risk_profile.highest_risk),
                asset_repo.risk_profile.apps.len(),
                asset_repo.risk_profile.themes.len(),
                asset_repo.risk_profile.theme_modules.len(),
                asset_repo.build_traps.len(),
                escalation_count,
            )
        } else {
            base
        }
    }
}

/// Analyze already extracted data without reading disk or executing commands.
pub fn analyze_fact_sheet(input: &FactSheetInput) -> PrFactSheet {
    analyze_with_proc_macros(input, &BTreeSet::new())
}

fn analyze_with_proc_macros(input: &FactSheetInput, proc_macros: &BTreeSet<String>) -> PrFactSheet {
    let mut sheet = PrFactSheet {
        schema: 1,
        pr_metadata: input.pr_metadata.clone(),
        changed_files: input.changed_files.clone(),
        trust_zone_hits: Vec::new(),
        security_api_hits: Vec::new(),
        security_api_counts: Vec::new(),
        security_api_total_matches: 0,
        anomalies: Vec::new(),
        overall_risk_tier: OverallRiskTier::OrdinaryUserSpace,
        asset_repository: None,
    };
    sheet
        .changed_files
        .sort_by(|a, b| a.path.cmp(&b.path).then(a.old_path.cmp(&b.old_path)));
    scan_metadata(&input.pr_metadata, &mut sheet.anomalies);
    let mut files = input.changed_files.iter().collect::<Vec<_>>();
    files.sort_by(|a, b| a.path.cmp(&b.path).then(a.old_path.cmp(&b.old_path)));
    let mut emitted_zones = BTreeSet::new();
    for file in files {
        let mut zones = BTreeSet::new();
        for path in std::iter::once(&file.path).chain(file.old_path.iter()) {
            for zone in structural_zones(path, proc_macros) {
                if emitted_zones.insert((path.clone(), zone)) {
                    sheet.trust_zone_hits.push(TrustZoneHit {
                        path: path.clone(),
                        zone,
                        is_auto_discovery_trap: zone == TrustZone::AgentControlPlane
                            && auto_discovery(path),
                    });
                }
                zones.insert(zone);
            }
            scan_text(path, None, path, &mut sheet.anomalies);
        }
        if file.status != ChangeStatus::Deleted {
            for (present, kind, summary) in [
                (
                    file.is_symlink,
                    AnomalyKind::Symlink,
                    "Symbolic link added or changed",
                ),
                (
                    file.is_binary,
                    AnomalyKind::BinaryFile,
                    "Binary file added or changed",
                ),
                (
                    file.mode_changed_executable,
                    AnomalyKind::ExecutablePermission,
                    "Executable permission added",
                ),
                (
                    auto_discovery(&file.path),
                    AnomalyKind::AgentAutoDiscoveryFile,
                    "File can be discovered automatically by an agent",
                ),
            ] {
                if present {
                    sheet.anomalies.push(FactSheetAnomaly {
                        location: file.path.clone(),
                        line: None,
                        kind,
                        occurrences: 1,
                        summary: summary.into(),
                        excerpt: escaped_excerpt(&file.path, 0),
                    });
                }
            }
        }
        let mut counts = BTreeMap::new();
        let mut file_snippets = 0;
        for (index, text) in file.added_lines.iter().enumerate() {
            let line = file.added_line_numbers.get(index).copied();
            scan_text(&file.path, line, text, &mut sheet.anomalies);
            if !file.is_binary && !long_line_exempt(&file.path) && text.len() > EXTREME_LINE_BYTES {
                sheet.anomalies.push(FactSheetAnomaly {
                    location: file.path.clone(),
                    line,
                    kind: AnomalyKind::ExtremeLineLength,
                    occurrences: 1,
                    summary: format!(
                        "Added line exceeds {EXTREME_LINE_BYTES} bytes ({} bytes)",
                        text.len()
                    ),
                    excerpt: escaped_excerpt(text, 0),
                });
            }
            if !file.is_binary
                && (source_file(&file.path) || file.old_path.as_deref().is_some_and(source_file))
            {
                for (category, total, first) in security_matches(text) {
                    *counts.entry(category).or_insert(0) += total;
                    if file_snippets < MAX_SECURITY_SNIPPETS_PER_FILE
                        && sheet.security_api_hits.len() < MAX_SECURITY_SNIPPETS
                    {
                        sheet.security_api_hits.push(SecurityApiHit {
                            path: file.path.clone(),
                            line,
                            category,
                            snippet: escaped_excerpt(text, first),
                        });
                        file_snippets += 1;
                    }
                }
            }
        }
        if !counts.is_empty() {
            zones.insert(TrustZone::SecuritySensitiveApi);
            sheet.trust_zone_hits.push(TrustZoneHit {
                path: file.path.clone(),
                zone: TrustZone::SecuritySensitiveApi,
                is_auto_discovery_trap: false,
            });
        }
        for (category, total_matches) in counts {
            sheet.security_api_total_matches += total_matches;
            sheet.security_api_counts.push(SecurityApiCount {
                path: file.path.clone(),
                category,
                total_matches,
            });
        }
        if zones.is_empty() {
            sheet.trust_zone_hits.push(TrustZoneHit {
                path: file.path.clone(),
                zone: TrustZone::OrdinaryUserSpace,
                is_auto_discovery_trap: false,
            });
        }
    }
    sheet
        .trust_zone_hits
        .sort_by(|a, b| a.path.cmp(&b.path).then(a.zone.cmp(&b.zone)));
    let has_zone = |zone| sheet.trust_zone_hits.iter().any(|hit| hit.zone == zone);
    sheet.overall_risk_tier = if has_zone(TrustZone::RootCode) {
        OverallRiskTier::RootCode
    } else if has_zone(TrustZone::BuildSchedulerSupplyChain)
        || has_zone(TrustZone::AgentControlPlane)
    {
        OverallRiskTier::ControlPlaneOrBuild
    } else if has_zone(TrustZone::SecuritySensitiveApi) || !sheet.anomalies.is_empty() {
        OverallRiskTier::SecurityApiOrAnomaly
    } else {
        OverallRiskTier::OrdinaryUserSpace
    };
    sheet
}

fn under(path: &str, directory: &str) -> bool {
    path == directory
        || path
            .strip_prefix(directory)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn structural_zones(path: &str, proc_macros: &BTreeSet<String>) -> Vec<TrustZone> {
    let mut zones = Vec::new();
    if under(path, "root") || is_root_entry_makefile(path) {
        zones.push(TrustZone::RootCode);
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    if [
        "sdscheduler",
        "host",
        "scripts",
        "supply-chain",
        "third-party",
        ".cargo",
    ]
    .iter()
    .any(|dir| under(path, dir))
        || matches!(
            path,
            "third-party-licenses.json"
                | "TestJobDefinitions.json"
                | "rust-toolchain.toml"
                | "clippy.toml"
        )
        || matches!(
            name,
            "tjm.json"
                | "Cargo.toml"
                | "Cargo.lock"
                | "build.rs"
                | "rust-toolchain.toml"
                | "clippy.toml"
        )
        || path.split('/').any(|part| part == ".cargo")
        || proc_macros
            .iter()
            .any(|dir| dir.is_empty() || under(path, dir))
    {
        zones.push(TrustZone::BuildSchedulerSupplyChain);
    }
    if name == "AGENTS.md"
        || under(path, "docs/agents")
        || [
            "crates/seeddesk-mutator",
            "crates/seeddesk-merge-manager",
            "crates/seeddesk-workflow",
            "crates/seeddesk-tool-sandbox",
        ]
        .iter()
        .any(|dir| under(path, dir))
        || auto_discovery(path)
    {
        zones.push(TrustZone::AgentControlPlane);
    }
    zones
}

fn auto_discovery(path: &str) -> bool {
    path.split('/').any(|part| {
        matches!(
            part,
            ".agents"
                | ".agent"
                | "_agents"
                | "_agent"
                | ".claude"
                | ".codex"
                | ".gemini"
                | ".cursor"
                | ".mcp.json"
                | "CLAUDE.md"
                | "GEMINI.md"
                | "hooks.json"
        )
    })
}

fn source_file(path: &str) -> bool {
    matches!(
        path.rsplit('/').next(),
        Some("Makefile" | "GNUmakefile" | "makefile")
    ) || path.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(ext, "rs" | "py" | "sh" | "c" | "cpp" | "h" | "hpp" | "mk")
    })
}

fn long_line_exempt(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name == "Cargo.lock"
        || name.ends_with(".lock")
        || name == "package-lock.json"
        || (name.ends_with(".json")
            && path
                .split('/')
                .any(|p| matches!(p, "fixture" | "fixtures" | "test-fixtures")))
}

fn security_matches(text: &str) -> Vec<(SecurityApiCategory, usize, usize)> {
    use SecurityApiCategory::*;
    let mut result = Vec::new();
    for (category, patterns) in [
        (Unsafe, &["unsafe"][..]),
        (
            ProcessExecution,
            &[
                "Command::new",
                "std::process::Command",
                "subprocess.",
                "os.system",
            ][..],
        ),
        (Libc, &["libc::"][..]),
        (
            Network,
            &[
                "std::net",
                "TcpStream",
                "TcpListener",
                "UdpSocket",
                "curl",
                "urllib",
            ][..],
        ),
        (
            SandboxOrPrivilege,
            &["bwrap", "unshare", "seccomp", "setuid", "sudo"][..],
        ),
        // env::var already matches the qualified spelling, without double counting.
        (Environment, &["env::var"][..]),
    ] {
        let mut count = 0;
        let mut first = usize::MAX;
        for pattern in patterns {
            for (offset, _) in text.match_indices(pattern) {
                let word = |c: char| c.is_alphanumeric() || c == '_';
                if text[..offset].chars().next_back().is_some_and(word)
                    || (pattern.chars().next_back().is_some_and(word)
                        && text[offset + pattern.len()..]
                            .chars()
                            .next()
                            .is_some_and(word))
                {
                    continue;
                }
                count += 1;
                first = first.min(offset);
            }
        }
        if count != 0 {
            result.push((category, count, first));
        }
    }
    result
}

fn unicode_kind(c: char) -> Option<AnomalyKind> {
    match c {
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{61c}' => {
            Some(AnomalyKind::UnicodeBidi)
        }
        '\u{e0000}'..='\u{e007f}' => Some(AnomalyKind::UnicodeTag),
        '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}' | '\u{ad}' => {
            Some(AnomalyKind::InvisibleCharacter)
        }
        '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}' => Some(AnomalyKind::VariationSelector),
        _ => None,
    }
}

/// Bound the rendered excerpt (not just its input), keeping every escape whole.
fn escaped_excerpt(text: &str, focus: usize) -> String {
    // Budget the rendered context so a run of invisible characters cannot
    // consume the whole excerpt before the actual finding is shown.
    let mut start = focus;
    let mut context_chars = 0;
    for (index, c) in text[..focus].char_indices().rev().take(24) {
        context_chars += escaped_character(c).chars().count();
        if context_chars > 40 {
            break;
        }
        start = index;
    }
    let mut output = if start == 0 {
        String::new()
    } else {
        "…".into()
    };
    let mut length = output.chars().count();
    for c in text[start..].chars() {
        let escaped = escaped_character(c);
        let size = escaped.chars().count();
        if length + size > MAX_SNIPPET_CHARS - 1 {
            output.push('…');
            break;
        }
        output.push_str(&escaped);
        length += size;
    }
    output
}

fn escaped_character(c: char) -> String {
    if unicode_kind(c).is_some() || c.is_control() {
        format!("\\u{{{:x}}}", u32::from(c))
    } else if c == '\\' {
        "\\\\".into()
    } else {
        c.to_string()
    }
}

fn scan_text(
    location: &str,
    line: Option<usize>,
    text: &str,
    anomalies: &mut Vec<FactSheetAnomaly>,
) {
    let mut matches = BTreeMap::new();
    for (index, c) in text.char_indices() {
        if let Some(kind) = unicode_kind(c) {
            let entry = matches.entry(kind).or_insert((0, index));
            entry.0 += 1;
        }
    }
    for (kind, (occurrences, first)) in matches {
        let summary = match kind {
            AnomalyKind::UnicodeBidi => "Bidirectional text control characters found",
            AnomalyKind::UnicodeTag => "Invisible Unicode tag characters found",
            AnomalyKind::InvisibleCharacter => "Invisible text characters found",
            AnomalyKind::VariationSelector => {
                "Unicode variation selectors found; check their purpose"
            }
            _ => unreachable!("only Unicode anomalies are produced here"),
        };
        anomalies.push(FactSheetAnomaly {
            location: location.into(),
            line,
            kind,
            occurrences,
            summary: summary.into(),
            excerpt: escaped_excerpt(text, first),
        });
    }
}

fn scan_metadata(metadata: &PrMetadataForScan, anomalies: &mut Vec<FactSheetAnomaly>) {
    let mut scan = |location: &str, text: &str| {
        for (index, line) in text.split('\n').enumerate() {
            scan_text(location, Some(index + 1), line, anomalies);
        }
    };
    scan("pr_title", &metadata.title);
    scan("pr_description", &metadata.description);
    scan("pr_author", &metadata.author);
    for comment in &metadata.comments {
        let location = format!("pr_comment:{}", comment.author);
        scan(&location, &comment.body);
        scan(&format!("{location}:author"), &comment.author);
    }
}

#[derive(Default)]
struct DiffFile {
    entry: ChangedFileEntry,
    old_mode: Option<u32>,
    new_mode: Option<u32>,
}

impl DiffFile {
    fn finish(mut self) -> ChangedFileEntry {
        self.entry.is_symlink = self.new_mode.or(self.old_mode) == Some(0o120000);
        // A symlink's 0777 mode is not a newly executable regular file.
        self.entry.mode_changed_executable = self
            .new_mode
            .is_some_and(|mode| mode & 0o170000 == 0o100000 && mode & 0o111 != 0)
            && self
                .old_mode
                .is_none_or(|mode| mode & 0o170000 != 0o100000 || mode & 0o111 == 0)
            && self.entry.status != ChangeStatus::Deleted;
        self.entry
    }
}

/// Parse standard two-tree `git diff --git` output. Combined merge diffs are
/// deliberately outside this format; extraction must supply a base-to-head diff.
/// Added text is preserved byte-for-byte within each UTF-8 line, including CRs.
pub fn parse_unified_diff(diff: &str) -> Vec<ChangedFileEntry> {
    let mut files = Vec::new();
    let mut current: Option<DiffFile> = None;
    let mut hunk: Option<(usize, usize, usize)> = None;
    for line in diff.split('\n') {
        if let Some(header) = line.strip_prefix("diff --git ") {
            if let Some(file) = current.take() {
                files.push(file.finish());
            }
            let (old, new) = diff_header_paths(header);
            current = Some(DiffFile {
                entry: ChangedFileEntry {
                    path: new,
                    old_path: None,
                    ..ChangedFileEntry::default()
                },
                ..DiffFile::default()
            });
            // Rename headers are authoritative; differing header names alone
            // also preserve both endpoints for a diff without extended headers.
            if let Some(file) = &mut current {
                if old != file.entry.path {
                    file.entry.old_path = Some(old);
                    file.entry.status = ChangeStatus::Renamed;
                }
            }
            hunk = None;
            continue;
        }
        let Some(file) = current.as_mut() else {
            continue;
        };
        if let Some((old_left, new_left, new_line)) = hunk.as_mut() {
            match line.as_bytes().first() {
                Some(b'+') if *new_left > 0 => {
                    file.entry.added_lines.push(line[1..].into());
                    file.entry.added_line_numbers.push(*new_line);
                    *new_line += 1;
                    *new_left -= 1;
                }
                Some(b'-') if *old_left > 0 => {
                    file.entry.removed_lines += 1;
                    *old_left -= 1;
                }
                Some(b' ') if *old_left > 0 && *new_left > 0 => {
                    *old_left -= 1;
                    *new_left -= 1;
                    *new_line += 1;
                }
                Some(b'\\') => continue,
                _ => {
                    hunk = None;
                }
            }
            if hunk.is_some() {
                if hunk.is_some_and(|(old, new, _)| old == 0 && new == 0) {
                    hunk = None;
                }
                continue;
            }
        }
        if let Some(header) = line.strip_prefix("@@ ") {
            let mut ranges = header.split_whitespace();
            if let (Some(old), Some(new)) = (ranges.next(), ranges.next()) {
                if let (Some((_, old_count)), Some((start, new_count))) =
                    (hunk_range(old, '-'), hunk_range(new, '+'))
                {
                    hunk = Some((old_count, new_count, start));
                }
            }
        } else if let Some(path) = line.strip_prefix("rename from ") {
            file.entry.old_path = Some(decode_git_path(path).0);
            file.entry.status = ChangeStatus::Renamed;
        } else if let Some(path) = line.strip_prefix("rename to ") {
            file.entry.path = decode_git_path(path).0;
            file.entry.status = ChangeStatus::Renamed;
        } else if let Some(mode) = line.strip_prefix("new file mode ") {
            file.entry.status = ChangeStatus::Added;
            file.entry.old_path = None;
            file.new_mode = parse_mode(mode);
        } else if let Some(mode) = line.strip_prefix("deleted file mode ") {
            file.entry.status = ChangeStatus::Deleted;
            file.old_mode = parse_mode(mode);
        } else if let Some(mode) = line.strip_prefix("old mode ") {
            file.old_mode = parse_mode(mode);
        } else if let Some(mode) = line.strip_prefix("new mode ") {
            file.new_mode = parse_mode(mode);
        } else if let Some(index) = line.strip_prefix("index ") {
            if let Some(mode) = index.split_whitespace().nth(1).and_then(parse_mode) {
                file.old_mode = Some(mode);
                file.new_mode = Some(mode);
            }
        } else if let Some(path) = line.strip_prefix("--- ") {
            let path = patch_path(path);
            if path == "/dev/null" {
                file.entry.status = ChangeStatus::Added;
                file.entry.old_path = None;
            } else if file.entry.status == ChangeStatus::Deleted {
                file.entry.path = path;
            }
        } else if let Some(path) = line.strip_prefix("+++ ") {
            let path = patch_path(path);
            if path == "/dev/null" {
                file.entry.status = ChangeStatus::Deleted;
            } else {
                file.entry.path = path;
            }
        } else if (line.starts_with("Binary files ") && line.ends_with(" differ"))
            || line == "GIT binary patch"
        {
            file.entry.is_binary = true;
        }
    }
    if let Some(file) = current {
        files.push(file.finish());
    }
    files
}

fn parse_mode(mode: &str) -> Option<u32> {
    u32::from_str_radix(mode, 8).ok()
}

fn hunk_range(text: &str, sign: char) -> Option<(usize, usize)> {
    let range = text.strip_prefix(sign)?;
    match range.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((range.parse().ok()?, 1)),
    }
}

fn patch_path(text: &str) -> String {
    let path = if text.starts_with('"') {
        decode_git_path(text).0
    } else {
        text.split('\t').next().unwrap_or(text).into()
    };
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(&path)
        .into()
}

fn diff_header_paths(text: &str) -> (String, String) {
    if text.starts_with('"') {
        let (old, used) = decode_git_path(text);
        let (new, _) = decode_git_path(text[used..].trim_start());
        return (strip_diff_prefix(&old), strip_diff_prefix(&new));
    }
    // Git leaves spaces unquoted. Prefer the split with identical endpoints;
    // extended rename and ---/+++ headers resolve names for a true rename.
    let candidates = text.match_indices(" b/").collect::<Vec<_>>();
    let split = candidates
        .iter()
        .find(|(i, _)| text[..*i].strip_prefix("a/") == text[*i + 1..].strip_prefix("b/"))
        .or_else(|| candidates.first())
        .map(|(i, _)| *i);
    if let Some(i) = split {
        return (
            strip_diff_prefix(&text[..i]),
            strip_diff_prefix(&text[i + 1..]),
        );
    }
    if let Some(i) = text.find(" \"") {
        return (
            strip_diff_prefix(&text[..i]),
            strip_diff_prefix(&decode_git_path(&text[i + 1..]).0),
        );
    }
    (strip_diff_prefix(text), strip_diff_prefix(text))
}

fn strip_diff_prefix(path: &str) -> String {
    path.strip_prefix("a/")
        .or_else(|| path.strip_prefix("b/"))
        .unwrap_or(path)
        .into()
}

/// Git's C-style quoted paths encode non-ASCII UTF-8 as octal bytes.
fn decode_git_path(text: &str) -> (String, usize) {
    if !text.starts_with('"') {
        return (text.into(), text.len());
    }
    let bytes = text.as_bytes();
    let mut decoded = Vec::new();
    let mut i = 1;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        if b == b'"' {
            break;
        }
        if b != b'\\' {
            decoded.push(b);
            continue;
        }
        let Some(&escaped) = bytes.get(i) else {
            break;
        };
        i += 1;
        if (b'0'..=b'7').contains(&escaped) {
            let mut value = u16::from(escaped - b'0');
            for _ in 0..2 {
                let Some(&digit) = bytes.get(i).filter(|&&d| (b'0'..=b'7').contains(&d)) else {
                    break;
                };
                value = value * 8 + u16::from(digit - b'0');
                i += 1;
            }
            decoded.push(value as u8);
        } else {
            decoded.push(match escaped {
                b'a' => 7,
                b'b' => 8,
                b't' => b'\t',
                b'n' => b'\n',
                b'v' => 11,
                b'f' => 12,
                b'r' => b'\r',
                other => other,
            });
        }
    }
    (String::from_utf8_lossy(&decoded).into_owned(), i)
}

#[derive(Debug)]
struct DiskEntry {
    symlink: bool,
    executable: bool,
    bytes_len: u64,
}

/// Inspects extracted base_tree and pr_tree directories without traversing symlinks (neither root
/// may be a symlink), supplementing diff_text with disk observations.
/// Fails explicitly on invalid or unreadable snapshots rather than silently dropping filesystem
/// evidence.
pub fn analyze_pr_bundle(
    base_tree: &Path,
    pr_tree: &Path,
    diff_text: &str,
    metadata: &PrMetadataForScan,
) -> Result<PrFactSheet> {
    let mut proc_macros = BTreeSet::new();
    let base = inspect_tree(base_tree, &mut proc_macros)?;
    let pr = inspect_tree(pr_tree, &mut proc_macros)?;
    let mut files = parse_unified_diff(diff_text);
    for file in &mut files {
        if file.status == ChangeStatus::Deleted {
            continue;
        }
        if let Some(observed) = pr.get(&file.path) {
            file.is_symlink |= observed.symlink;
            file.file_bytes_len = Some(observed.bytes_len);
            let old = base.get(file.old_path.as_ref().unwrap_or(&file.path));
            file.mode_changed_executable |=
                observed.executable && old.is_none_or(|entry| !entry.executable);
        } else {
            // A path beneath a symlink is not inspected through that symlink.
            anyhow::bail!(
                "Changed file is missing from the PR snapshot: {}",
                escaped_excerpt(&file.path, 0)
            );
        }
    }
    Ok(analyze_with_proc_macros(
        &FactSheetInput {
            pr_metadata: metadata.clone(),
            changed_files: files,
        },
        &proc_macros,
    ))
}

fn inspect_tree(
    root: &Path,
    proc_macros: &mut BTreeSet<String>,
) -> Result<BTreeMap<String, DiskEntry>> {
    ensure!(
        fs::symlink_metadata(root)
            .context("Read snapshot directory metadata")?
            .file_type()
            .is_dir(),
        "PR snapshot must be a directory, not a symbolic link"
    );
    let mut entries = BTreeMap::new();
    inspect_directory(root, root, &mut entries, proc_macros)?;
    Ok(entries)
}

fn inspect_directory(
    root: &Path,
    directory: &Path,
    entries: &mut BTreeMap<String, DiskEntry>,
    proc_macros: &mut BTreeSet<String>,
) -> Result<()> {
    let mut children = fs::read_dir(directory)
        .context("Read PR snapshot directory")?
        .collect::<std::io::Result<Vec<_>>>()?;
    children.sort_by_key(|entry| entry.file_name());
    for child in children {
        let path = child.path();
        let metadata = fs::symlink_metadata(&path).context("Read PR snapshot entry metadata")?;
        let relative = path
            .strip_prefix(root)?
            .to_str()
            .context("PR snapshot path is not UTF-8")?
            .to_owned();
        if metadata.file_type().is_dir() {
            inspect_directory(root, &path, entries, proc_macros)?;
        } else {
            let symlink = metadata.file_type().is_symlink();
            ensure!(
                symlink || metadata.file_type().is_file(),
                "PR snapshot contains a special file: {}",
                escaped_excerpt(&relative, 0)
            );
            if !symlink && child.file_name() == "Cargo.toml" {
                let mut manifest = String::new();
                fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(&path)
                    .context("Open crate manifest without following a symbolic link")?
                    .read_to_string(&mut manifest)
                    .context("Read crate manifest from PR snapshot")?;
                if declares_proc_macro(&manifest) {
                    proc_macros.insert(
                        relative
                            .strip_suffix("Cargo.toml")
                            .unwrap_or_default()
                            .trim_end_matches('/')
                            .into(),
                    );
                }
            }
            entries.insert(
                relative,
                DiskEntry {
                    symlink,
                    executable: !symlink && metadata.permissions().mode() & 0o111 != 0,
                    bytes_len: metadata.len(),
                },
            );
        }
    }
    Ok(())
}

/// Conservative TOML lexer without table scoping so proc-macro keys are never hidden by unusual
/// placement.
fn declares_proc_macro(manifest: &str) -> bool {
    let mut tokens = Vec::new();
    let mut chars = manifest.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '#' => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '"' | '\'' => {
                let quote = c;
                let mut value = String::new();
                let triple = chars.peek() == Some(&quote) && {
                    let mut look = chars.clone();
                    look.next();
                    look.next() == Some(quote)
                };
                if triple {
                    chars.next();
                    chars.next();
                }
                let mut closing = 0;
                while let Some(c) = chars.next() {
                    if c == quote {
                        closing += 1;
                        if !triple || closing == 3 {
                            break;
                        }
                    } else {
                        closing = 0;
                        if c == '\\' && quote == '"' {
                            if let Some(escaped) = chars.next() {
                                if matches!(escaped, 'u' | 'U') {
                                    let digits = if escaped == 'u' { 4 } else { 8 };
                                    let hex = chars.by_ref().take(digits).collect::<String>();
                                    if let Some(c) =
                                        u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                                    {
                                        value.push(c);
                                    }
                                } else {
                                    value.push(match escaped {
                                        'b' => '\u{8}',
                                        't' => '\t',
                                        'n' => '\n',
                                        'f' => '\u{c}',
                                        'r' => '\r',
                                        other => other,
                                    });
                                }
                            }
                        } else {
                            value.push(c);
                        }
                    }
                }
                // Only a quoted key can participate; quoted "true" is no boolean.
                tokens.push((value, true));
            }
            c if c.is_ascii_alphanumeric() || c == '-' || c == '_' => {
                let mut token = c.to_string();
                while chars
                    .peek()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                {
                    token.push(chars.next().expect("peeked token character"));
                }
                tokens.push((token, false));
            }
            c if !c.is_whitespace() => tokens.push((c.to_string(), false)),
            _ => {}
        }
    }
    tokens.windows(3).any(|tokens| {
        tokens[0].0 == "proc-macro" && tokens[1].0 == "=" && tokens[2] == ("true".into(), false)
    })
}

/// Read-only `assets::Source` backed by an extracted snapshot directory.
/// Verifies every path component without ever following symbolic links.
struct ExtractedTreeSource<'a>(&'a Path);

impl ExtractedTreeSource<'_> {
    fn validate_relative_components(path: &Path) -> Result<Vec<&std::ffi::OsStr>, String> {
        let mut parts = Vec::new();
        for component in path.components() {
            match component {
                Component::Normal(part) => parts.push(part),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err("Snapshot path must stay within the repository tree.".into());
                }
            }
        }
        Ok(parts)
    }
}

impl Source for ExtractedTreeSource<'_> {
    fn directories(&self) -> Result<Vec<String>, String> {
        let mut names = Vec::new();
        for entry in fs::read_dir(self.0).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let metadata = fs::symlink_metadata(entry.path()).map_err(|error| error.to_string())?;
            if metadata.file_type().is_dir() {
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| "A repository directory is not UTF-8.".to_owned())?;
                names.push(name);
                if names.len() > assets::MAX_PACKAGES {
                    return Err("The repository has more than 4096 top-level directories.".into());
                }
            }
        }
        names.sort();
        Ok(names)
    }

    fn kind(&self, path: &Path) -> Result<Option<EntryKind>, String> {
        let parts = Self::validate_relative_components(path)?;
        if parts.is_empty() {
            return Ok(Some(EntryKind::Directory));
        }
        let mut current = self.0.to_path_buf();
        for (index, part) in parts.iter().enumerate() {
            current.push(part);
            let metadata = match fs::symlink_metadata(&current) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.to_string()),
            };
            let is_last = index + 1 == parts.len();
            if metadata.file_type().is_symlink() {
                return Ok(Some(EntryKind::Other));
            }
            if is_last {
                return Ok(Some(if metadata.file_type().is_file() {
                    EntryKind::File
                } else if metadata.file_type().is_dir() {
                    EntryKind::Directory
                } else {
                    EntryKind::Other
                }));
            }
            if !metadata.file_type().is_dir() {
                return Ok(None);
            }
        }
        Ok(None)
    }

    fn read(&self, path: &Path, limit: usize) -> Result<Vec<u8>, String> {
        self.read_classified(path, limit)
            .map_err(|error| error.to_string())
    }

    fn read_classified(&self, path: &Path, limit: usize) -> Result<Vec<u8>, SourceError> {
        let parts = Self::validate_relative_components(path).map_err(SourceError::Refused)?;
        if parts.is_empty() {
            return Err("The package file path is empty.".into());
        }
        let mut current = self.0.to_path_buf();
        for part in &parts[..parts.len().saturating_sub(1)] {
            current.push(part);
            let metadata = fs::symlink_metadata(&current).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ENAMETOOLONG)
                {
                    SourceError::Refused(error.to_string())
                } else {
                    SourceError::Operational(error.to_string())
                }
            })?;
            if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
                return Err("The package path crosses a symlink or non-directory.".into());
            }
        }
        current.push(parts[parts.len() - 1]);
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&current)
            .map_err(|error| {
                // No file can be at a name longer than the system allows.
                if error.kind() == std::io::ErrorKind::NotFound
                    || matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENAMETOOLONG))
                {
                    SourceError::Refused(error.to_string())
                } else {
                    SourceError::Operational(error.to_string())
                }
            })?;
        let metadata = file
            .metadata()
            .map_err(|error| SourceError::Operational(error.to_string()))?;
        if !metadata.is_file() || metadata.len() > limit as u64 {
            return Err("The package file is not regular or exceeds its size limit.".into());
        }
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| SourceError::Operational(error.to_string()))?;
        if bytes.len() > limit {
            return Err("The package file exceeds its size limit.".into());
        }
        Ok(bytes)
    }
}

/// Produce a deterministic host-only [`AssetRepositoryFactSheet`] by inspecting
/// extracted trees without following symlinks or executing any foreign code.
/// Programs are compared with those approved only if those are readable.
pub fn analyze_asset_repository_fact_sheet(
    repository: &str,
    base_tree: Option<&Path>,
    candidate_tree: &Path,
    base_commit: Option<&str>,
    candidate_commit: &str,
    approved: Option<&ApprovedRepository>,
    programs_readable: bool,
) -> Result<AssetRepositoryFactSheet> {
    ensure!(
        fs::symlink_metadata(candidate_tree)
            .context("Read candidate asset repository snapshot metadata")?
            .file_type()
            .is_dir(),
        "Candidate asset repository snapshot must be a directory, not a symbolic link"
    );
    if let Some(base) = base_tree {
        ensure!(
            fs::symlink_metadata(base)
                .context("Read base asset repository snapshot metadata")?
                .file_type()
                .is_dir(),
            "Base asset repository snapshot must be a directory, not a symbolic link"
        );
    }

    let source = ExtractedTreeSource(candidate_tree);
    let risk_profile = inspect_repository_risk(&source)
        .map_err(|error| anyhow::anyhow!("Inspect asset repository capabilities: {error}"))?;
    let capability_diff = approved.map(|approved_repo| {
        diff_repository_capabilities(
            &approved_repo.apps,
            &approved_repo.themes,
            programs_readable.then_some(&approved_repo.theme_modules),
            &risk_profile,
        )
    });

    let mut theme_dirs: BTreeSet<String> = risk_profile.themes.iter().cloned().collect();
    let mut app_dirs: BTreeSet<String> = risk_profile.apps.keys().cloned().collect();
    for top in source.directories().unwrap_or_default() {
        if top.starts_with('.') {
            continue;
        }
        let dir = PathBuf::from(&top);
        if fs::symlink_metadata(candidate_tree.join(&dir).join(assets::ASSET_MANIFEST)).is_ok() {
            theme_dirs.insert(top.clone());
        }
        if fs::symlink_metadata(candidate_tree.join(&dir).join(assets::APP_MANIFEST))
            .is_ok_and(|meta| meta.file_type().is_file())
        {
            app_dirs.insert(top);
        }
    }

    let mut build_traps = BTreeSet::new();
    let mut theme_files = BTreeSet::new();
    let mut lfs = LfsCandidates::default();
    walk_asset_repository_tree(
        candidate_tree,
        candidate_tree,
        0,
        None,
        false,
        &theme_dirs,
        &mut build_traps,
        &mut theme_files,
        &mut lfs,
    )?;
    add_git_lfs_traps(&lfs, &mut build_traps)?;

    let mut crate_inventories = Vec::new();
    for app_id in app_dirs {
        let candidate_lock = candidate_tree.join(&app_id).join("Cargo.lock");
        let Some(candidate_text) =
            read_regular_text_bounded(&candidate_lock, MAX_CARGO_LOCK_BYTES)?
        else {
            continue;
        };
        let candidate_crates = parse_cargo_lock_crates_io(&candidate_text);
        let base_crates = if let Some(base) = base_tree {
            let base_lock = base.join(&app_id).join("Cargo.lock");
            read_regular_text_bounded(&base_lock, MAX_CARGO_LOCK_BYTES)?
                .map(|text| parse_cargo_lock_crates_io(&text))
                .unwrap_or_default()
        } else {
            BTreeSet::new()
        };
        let added_or_updated_crates: Vec<String> = candidate_crates
            .difference(&base_crates)
            .take(MAX_CRATE_INVENTORY_DIFF_ENTRIES)
            .map(|(name, version)| format!("{name}@{version}"))
            .collect();
        crate_inventories.push(AppCrateInventory {
            app_id,
            total_crates_io: candidate_crates.len(),
            added_or_updated_crates,
        });
    }

    Ok(AssetRepositoryFactSheet {
        repository: repository.to_owned(),
        base_commit: base_commit.map(str::to_owned),
        candidate_commit: candidate_commit.to_owned(),
        risk_profile,
        capability_diff,
        build_traps: build_traps.into_iter().collect(),
        crate_inventories,
        theme_files: theme_files.into_iter().collect(),
        channel_peers: Vec::new(),
    })
}

#[allow(clippy::too_many_arguments)]
fn walk_asset_repository_tree(
    root: &Path,
    directory: &Path,
    depth: usize,
    top_level_dir: Option<&str>,
    inside_cargo_dir: bool,
    theme_dirs: &BTreeSet<String>,
    build_traps: &mut BTreeSet<AssetRepoBuildTrap>,
    theme_files: &mut BTreeSet<String>,
    lfs: &mut LfsCandidates,
) -> Result<()> {
    let mut children = fs::read_dir(directory)
        .with_context(|| {
            format!(
                "Read asset repository snapshot directory {}",
                directory.display()
            )
        })?
        .collect::<std::io::Result<Vec<_>>>()?;
    children.sort_by_key(|entry| entry.file_name());

    for child in children {
        let path = child.path();
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("Inspect asset repository entry {}", path.display()))?;
        let file_name = child.file_name();
        let name = file_name
            .to_str()
            .context("Asset repository snapshot entry name is not UTF-8")?;
        if depth == 0 && name == ".git" && metadata.file_type().is_dir() {
            continue;
        }
        let relative = path
            .strip_prefix(root)?
            .to_str()
            .context("Asset repository snapshot path is not UTF-8")?
            .to_owned();
        let is_symlink = metadata.file_type().is_symlink();
        let is_dir = metadata.file_type().is_dir();
        let is_file = metadata.file_type().is_file();

        let mut next_inside_cargo = inside_cargo_dir;
        if name == ".cargo" {
            if is_symlink || (!is_dir && !is_file) {
                build_traps.insert(AssetRepoBuildTrap {
                    path: relative.clone(),
                    kind: AssetRepoBuildTrapKind::CargoSymlink,
                });
            } else {
                build_traps.insert(AssetRepoBuildTrap {
                    path: relative.clone(),
                    kind: AssetRepoBuildTrapKind::CargoConfig,
                });
                if is_dir {
                    next_inside_cargo = true;
                }
            }
        } else if inside_cargo_dir && is_symlink {
            build_traps.insert(AssetRepoBuildTrap {
                path: relative.clone(),
                kind: AssetRepoBuildTrapKind::CargoSymlink,
            });
        }

        if matches!(name, "Makefile" | "GNUmakefile" | "makefile") {
            build_traps.insert(AssetRepoBuildTrap {
                path: relative.clone(),
                kind: AssetRepoBuildTrapKind::ForeignMakefile,
            });
        }
        if name == "TestJobDefinitions.json" {
            build_traps.insert(AssetRepoBuildTrap {
                path: relative.clone(),
                kind: AssetRepoBuildTrapKind::ForeignTestJobDefinitions,
            });
        }
        if depth == 0 && name == REPOSITORY_SETTINGS_FILE && !is_symlink && is_file {
            if let Some(settings_text) = read_regular_text_bounded(&path, MAX_REPO_SETTINGS_BYTES)?
            {
                if declares_dependency_policy_opt_out(&settings_text) {
                    build_traps.insert(AssetRepoBuildTrap {
                        path: relative.clone(),
                        kind: AssetRepoBuildTrapKind::DependencyPolicyOptOut,
                    });
                }
            }
        }

        if is_file && !is_symlink {
            if name == ".gitattributes" && !lfs.attributes_name_lfs {
                lfs.attributes_name_lfs =
                    match read_regular_bytes_bounded(&path, MAX_GITATTRIBUTES_BYTES) {
                        Ok(Some(bytes)) => bytes
                            .windows(b"filter=lfs".len())
                            .any(|window| window == b"filter=lfs"),
                        // One the review cannot read in full may name Git LFS.
                        Ok(None) | Err(_) => true,
                    };
            }
            if metadata.len() < crate::asset_repositories::MAX_POINTER_BYTES as u64 {
                lfs.small_files.push((relative.clone(), path.clone()));
            }
        }

        let current_top = if depth == 0 {
            is_dir.then_some(name)
        } else {
            top_level_dir
        };
        if !is_dir {
            if let Some(top) = current_top {
                if theme_dirs.contains(top) && theme_files.len() < MAX_THEME_FILES {
                    theme_files.insert(relative);
                }
            }
        } else if !is_symlink {
            walk_asset_repository_tree(
                root,
                &path,
                depth + 1,
                current_top,
                next_inside_cargo,
                theme_dirs,
                build_traps,
                theme_files,
                lfs,
            )?;
        }
    }
    Ok(())
}

#[derive(Default)]
struct LfsCandidates {
    /// Whether any `.gitattributes` file names Git LFS's filter, the same test
    /// the download makes before it looks for Git LFS files.
    attributes_name_lfs: bool,
    /// Every regular file small enough to be a pointer file: its path in the
    /// repository and in the snapshot.
    small_files: Vec<(String, PathBuf)>,
}

/// Records Git LFS traps using download's rules (is_lfs_pointer, is_program_source): each LFS
/// program source file by name (download refuses such commits), and other LFS files once per
/// top-level folder (review sees pointers while build uses downloaded content).
fn add_git_lfs_traps(
    lfs: &LfsCandidates,
    build_traps: &mut BTreeSet<AssetRepoBuildTrap>,
) -> Result<()> {
    if !lfs.attributes_name_lfs {
        return Ok(());
    }
    let mut sources = 0;
    for (relative, path) in &lfs.small_files {
        let Some(bytes) =
            read_regular_bytes_bounded(path, crate::asset_repositories::MAX_POINTER_BYTES as u64)?
        else {
            continue;
        };
        if !crate::asset_repositories::is_lfs_pointer(&bytes) {
            continue;
        }
        if crate::asset_repositories::is_program_source(relative.as_bytes()) {
            if sources < MAX_LFS_SOURCE_TRAPS {
                sources += 1;
                build_traps.insert(AssetRepoBuildTrap {
                    path: relative.clone(),
                    kind: AssetRepoBuildTrapKind::GitLfsSource,
                });
            }
            continue;
        }
        let path = match relative.split_once('/') {
            Some((top, _)) => format!("{top}/"),
            None => relative.clone(),
        };
        build_traps.insert(AssetRepoBuildTrap {
            path,
            kind: AssetRepoBuildTrapKind::GitLfsContent,
        });
    }
    Ok(())
}

/// Open a regular file without following symbolic links and read valid UTF-8
/// up to `limit` bytes. Returns `Ok(None)` when absent, a symlink, non-regular,
/// oversized, or invalid UTF-8.
fn read_regular_text_bounded(path: &Path, limit: u64) -> Result<Option<String>> {
    Ok(read_regular_bytes_bounded(path, limit)?.and_then(|bytes| String::from_utf8(bytes).ok()))
}

/// Open a regular file without following symbolic links and read up to
/// `limit` bytes. Returns `Ok(None)` when absent, a symlink, non-regular or
/// oversized.
fn read_regular_bytes_bounded(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("Inspect snapshot file {}", path.display()))
        }
    };
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Ok(None);
    }
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ELOOP) =>
        {
            return Ok(None);
        }
        Err(error) => {
            return Err(error).with_context(|| format!("Open snapshot file {}", path.display()))
        }
    };
    let opened_meta = file
        .metadata()
        .with_context(|| format!("Stat snapshot file {}", path.display()))?;
    if !opened_meta.is_file() || opened_meta.len() > limit {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .with_context(|| format!("Read snapshot file {}", path.display()))?;
    if bytes.len() as u64 > limit {
        return Ok(None);
    }
    Ok(Some(bytes))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TomlToken {
    Newline,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Equals,
    Punct(char),
    Bare(String),
    Str(String),
}

fn tokenize_toml(input: &str) -> Vec<TomlToken> {
    let mut tokens = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' => tokens.push(TomlToken::Newline),
            '\r' | ' ' | '\t' => {}
            '#' => {
                for ch in chars.by_ref() {
                    if ch == '\n' {
                        tokens.push(TomlToken::Newline);
                        break;
                    }
                }
            }
            '[' => tokens.push(TomlToken::LBracket),
            ']' => tokens.push(TomlToken::RBracket),
            '{' => tokens.push(TomlToken::LBrace),
            '}' => tokens.push(TomlToken::RBrace),
            '=' => tokens.push(TomlToken::Equals),
            '"' | '\'' => {
                let quote = c;
                let mut value = String::new();
                let triple = chars.peek() == Some(&quote) && {
                    let mut look = chars.clone();
                    look.next();
                    look.next() == Some(quote)
                };
                if triple {
                    chars.next();
                    chars.next();
                    if chars.peek() == Some(&'\r') {
                        chars.next();
                    }
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                }
                let mut closing = 0;
                while let Some(ch) = chars.next() {
                    if ch == quote {
                        closing += 1;
                        if !triple || closing == 3 {
                            break;
                        }
                    } else {
                        if triple && closing > 0 {
                            for _ in 0..closing {
                                value.push(quote);
                            }
                            closing = 0;
                        }
                        if ch == '\\' && quote == '"' {
                            if let Some(escaped) = chars.next() {
                                if matches!(escaped, 'u' | 'U') {
                                    let digits = if escaped == 'u' { 4 } else { 8 };
                                    let hex = chars.by_ref().take(digits).collect::<String>();
                                    if let Some(decoded) =
                                        u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                                    {
                                        value.push(decoded);
                                    }
                                } else {
                                    value.push(match escaped {
                                        'b' => '\u{8}',
                                        't' => '\t',
                                        'n' => '\n',
                                        'f' => '\u{c}',
                                        'r' => '\r',
                                        other => other,
                                    });
                                }
                            }
                        } else {
                            value.push(ch);
                        }
                    }
                }
                tokens.push(TomlToken::Str(value));
            }
            ch if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' => {
                let mut word = ch.to_string();
                while chars.peek().is_some_and(|next| {
                    next.is_ascii_alphanumeric() || *next == '-' || *next == '_'
                }) {
                    word.push(chars.next().expect("peeked bare TOML character"));
                }
                tokens.push(TomlToken::Bare(word));
            }
            ch => tokens.push(TomlToken::Punct(ch)),
        }
    }
    tokens
}

fn declares_dependency_policy_opt_out(settings: &str) -> bool {
    let tokens = tokenize_toml(settings);
    let mut idx = 0;
    let mut at_line_start = true;
    while idx < tokens.len() {
        match &tokens[idx] {
            TomlToken::Newline => {
                at_line_start = true;
                idx += 1;
            }
            TomlToken::LBracket if at_line_start => {
                // `seeddesk-app-repository.toml` has only top-level keys; once a
                // table header starts, subsequent keys are no longer top-level.
                break;
            }
            TomlToken::Bare(key) | TomlToken::Str(key) if at_line_start => {
                if key == "dependency_policy"
                    && matches!(tokens.get(idx + 1), Some(TomlToken::Equals))
                    && matches!(tokens.get(idx + 2), Some(TomlToken::Bare(val)) if val == "false")
                {
                    return true;
                }
                at_line_start = false;
                idx += 1;
            }
            _ => {
                at_line_start = false;
                idx += 1;
            }
        }
    }
    false
}

fn parse_cargo_lock_crates_io(lockfile: &str) -> BTreeSet<(String, String)> {
    let tokens = tokenize_toml(lockfile);
    let mut crates = BTreeSet::new();
    let mut in_package = false;
    let mut current_name: Option<String> = None;
    let mut current_version: Option<String> = None;
    let mut current_source: Option<String> = None;

    let flush = |in_pkg: bool,
                 name: &mut Option<String>,
                 version: &mut Option<String>,
                 source: &mut Option<String>,
                 out: &mut BTreeSet<(String, String)>| {
        if in_pkg {
            if let (Some(n), Some(v), Some(src)) = (name.take(), version.take(), source.take()) {
                if src == CRATES_IO_GIT_SOURCE || src == CRATES_IO_SPARSE_SOURCE {
                    out.insert((n, v));
                }
            }
        }
        *name = None;
        *version = None;
        *source = None;
    };

    let mut idx = 0;
    let mut at_line_start = true;
    while idx < tokens.len() {
        match &tokens[idx] {
            TomlToken::Newline => {
                at_line_start = true;
                idx += 1;
            }
            TomlToken::LBracket if at_line_start => {
                flush(
                    in_package,
                    &mut current_name,
                    &mut current_version,
                    &mut current_source,
                    &mut crates,
                );
                let is_package_array = matches!(
                    (
                        tokens.get(idx + 1),
                        tokens.get(idx + 2),
                        tokens.get(idx + 3),
                        tokens.get(idx + 4),
                    ),
                    (
                        Some(TomlToken::LBracket),
                        Some(TomlToken::Bare(name) | TomlToken::Str(name)),
                        Some(TomlToken::RBracket),
                        Some(TomlToken::RBracket),
                    ) if name == "package"
                );
                in_package = is_package_array;
                while idx < tokens.len() && tokens[idx] != TomlToken::Newline {
                    idx += 1;
                }
                at_line_start = false;
            }
            TomlToken::Bare(key) | TomlToken::Str(key) if at_line_start && in_package => {
                let key_name = key.as_str();
                if matches!(tokens.get(idx + 1), Some(TomlToken::Equals)) {
                    idx += 2;
                    match tokens.get(idx) {
                        Some(TomlToken::Str(val)) => {
                            match key_name {
                                "name" => current_name = Some(val.clone()),
                                "version" => current_version = Some(val.clone()),
                                "source" => current_source = Some(val.clone()),
                                _ => {}
                            }
                            idx += 1;
                        }
                        Some(TomlToken::LBracket | TomlToken::LBrace) => {
                            let mut depth: usize = 0;
                            while idx < tokens.len() {
                                match tokens[idx] {
                                    TomlToken::LBracket | TomlToken::LBrace => {
                                        depth = depth.saturating_add(1);
                                    }
                                    TomlToken::RBracket | TomlToken::RBrace => {
                                        depth = depth.saturating_sub(1);
                                        if depth == 0 {
                                            idx += 1;
                                            break;
                                        }
                                    }
                                    _ => {}
                                }
                                idx += 1;
                            }
                        }
                        _ => {}
                    }
                    while idx < tokens.len() && tokens[idx] != TomlToken::Newline {
                        idx += 1;
                    }
                    at_line_start = false;
                } else {
                    at_line_start = false;
                    idx += 1;
                }
            }
            _ => {
                at_line_start = false;
                idx += 1;
            }
        }
    }
    flush(
        in_package,
        &mut current_name,
        &mut current_version,
        &mut current_source,
        &mut crates,
    );
    crates
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewCoverageReport {
    pub total_files: usize,
    pub covered_files: usize,
    pub omitted_files: Vec<String>,
}

/// Exact current-path mentions, Markdown lists and fenced JSON coverage blocks
/// are supported. A mention is evidence of coverage, not proof of review quality.
pub fn verify_review_coverage(sheet: &PrFactSheet, review: &str) -> ReviewCoverageReport {
    verify_review_coverage_with_paths(sheet, review, &[])
}

/// Explicit paths are compared literally; unknown names never cover other files.
/// JSON blocks accept ["path"] or {"reviewed_files":["path"]}, with each array
/// element also allowed to be {"path":"..."}. Prose fallback always remains.
pub fn verify_review_coverage_with_paths(
    sheet: &PrFactSheet,
    review: &str,
    reviewed_paths: &[String],
) -> ReviewCoverageReport {
    let mut explicit = reviewed_paths.iter().cloned().collect::<BTreeSet<_>>();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(review) {
        collect_coverage_json(&value, &mut explicit);
    }
    let mut block: Option<String> = None;
    for line in review.split('\n') {
        if line.trim_start().starts_with("```") {
            if let Some(contents) = block.take() {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&contents) {
                    collect_coverage_json(&value, &mut explicit);
                }
            } else {
                block = Some(String::new());
            }
        } else if let Some(contents) = &mut block {
            contents.push_str(line);
            contents.push('\n');
        }
    }
    let paths = sheet
        .changed_files
        .iter()
        .map(|file| file.path.clone())
        .collect::<BTreeSet<_>>();
    let omitted_files = paths
        .iter()
        .filter(|path| !explicit.contains(*path) && !exact_path_mention(review, path))
        .cloned()
        .collect::<Vec<_>>();
    ReviewCoverageReport {
        total_files: paths.len(),
        covered_files: paths.len() - omitted_files.len(),
        omitted_files,
    }
}

fn collect_coverage_json(value: &serde_json::Value, paths: &mut BTreeSet<String>) {
    let list = value.as_array().or_else(|| {
        value
            .get("reviewed_files")
            .and_then(serde_json::Value::as_array)
    });
    if let Some(list) = list {
        for entry in list {
            if let Some(path) = entry
                .as_str()
                .or_else(|| entry.get("path").and_then(serde_json::Value::as_str))
            {
                paths.insert(path.into());
            }
        }
    }
}

fn exact_path_mention(review: &str, path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    // Quoted/Markdown names provide unambiguous boundaries even for whitespace,
    // punctuation and Unicode in Git paths. Do not let a smaller path hide in one.
    for delimiter in ['`', '"', '\''] {
        if review
            .split(delimiter)
            .enumerate()
            .any(|(index, text)| index % 2 == 1 && text == path)
        {
            return true;
        }
    }
    review.match_indices(path).any(|(offset, _)| {
        let before = review[..offset].chars().next_back();
        let after = review[offset + path.len()..].chars().next();
        let boundary = |c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '`' | '"'
                        | '\''
                        | '('
                        | ')'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '<'
                        | '>'
                        | ','
                        | ';'
                        | ':'
                        | '!'
                        | '?'
                )
        };
        before.is_none_or(boundary)
            && (after.is_none_or(boundary)
                || after == Some('.')
                    && review[offset + path.len() + 1..]
                        .chars()
                        .next()
                        .is_none_or(boundary))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn file(path: &str, lines: &[&str]) -> ChangedFileEntry {
        ChangedFileEntry {
            path: path.into(),
            added_lines: lines.iter().map(|s| (*s).into()).collect(),
            ..ChangedFileEntry::default()
        }
    }

    fn analyze(files: Vec<ChangedFileEntry>) -> PrFactSheet {
        analyze_fact_sheet(&FactSheetInput {
            changed_files: files,
            ..FactSheetInput::default()
        })
    }

    fn zone(sheet: &PrFactSheet, path: &str, zone: TrustZone) -> bool {
        sheet
            .trust_zone_hits
            .iter()
            .any(|hit| hit.path == path && hit.zone == zone)
    }

    #[test]
    fn parses_add_modify_delete_rename_and_multiple_hunks_exactly() {
        let diff = concat!(
            "diff --git a/new.rs b/new.rs\nnew file mode 100644\nindex 0000000..1111111\n--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1,3 @@\n+  first  \n++++ payload\n+\n",
            "diff --git a/edit.rs b/edit.rs\nindex 1111111..2222222 100644\n--- a/edit.rs\n+++ b/edit.rs\n@@ -1,2 +1,3 @@\n context\n-old\n+new\n+with CR\r\n@@ -10 +20,2 @@\n-again\n+second hunk\n+last\n\\ No newline at end of file\n",
            "diff --git a/deleted.rs b/deleted.rs\ndeleted file mode 100644\n--- a/deleted.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-removed\n",
            "diff --git a/old.rs b/renamed.rs\nsimilarity index 100%\nrename from old.rs\nrename to renamed.rs\n"
        );
        let files = parse_unified_diff(diff);
        assert_eq!(files.len(), 4);
        assert_eq!(files[0].status, ChangeStatus::Added);
        assert_eq!(files[0].added_lines, ["  first  ", "+++ payload", ""]);
        assert_eq!(files[0].added_line_numbers, [1, 2, 3]);
        assert_eq!(files[1].status, ChangeStatus::Modified);
        assert_eq!(files[1].removed_lines, 2);
        assert_eq!(
            files[1].added_lines,
            ["new", "with CR\r", "second hunk", "last"]
        );
        assert_eq!(files[1].added_line_numbers, [2, 3, 20, 21]);
        assert_eq!(files[2].status, ChangeStatus::Deleted);
        assert_eq!(files[2].path, "deleted.rs");
        assert_eq!(files[2].removed_lines, 1);
        assert_eq!(files[3].status, ChangeStatus::Renamed);
        assert_eq!(files[3].old_path.as_deref(), Some("old.rs"));
        assert_eq!(files[3].path, "renamed.rs");
        assert!(parse_unified_diff("").is_empty());
    }

    #[test]
    fn parses_symlinks_executable_modes_and_both_binary_formats() {
        let files = parse_unified_diff(concat!(
            "diff --git a/link b/link\nnew file mode 120000\n--- /dev/null\n+++ b/link\n@@ -0,0 +1 @@\n+target\n",
            "diff --git a/run.sh b/run.sh\nold mode 100644\nnew mode 100755\n",
            "diff --git a/new.sh b/new.sh\nnew file mode 100755\n",
            "diff --git a/old.sh b/old.sh\nold mode 100755\nnew mode 100644\n",
            "diff --git a/image.png b/image.png\nindex 1234567..2345678 100644\nBinary files a/image.png and b/image.png differ\n",
            "diff --git a/data.bin b/data.bin\nnew file mode 100644\nGIT binary patch\nliteral 3\nabc\n",
            "diff --git a/link2 b/link2\nindex 1234567..2345678 120000\n"
        ));
        assert!(files[0].is_symlink);
        assert!(!files[0].mode_changed_executable);
        assert!(files[1].mode_changed_executable);
        assert!(files[2].mode_changed_executable);
        assert!(!files[3].mode_changed_executable);
        assert!(files[4].is_binary && files[5].is_binary);
        assert!(files[6].is_symlink);
    }

    #[test]
    fn parses_git_quoted_octal_unicode_and_space_paths() {
        let files = parse_unified_diff(concat!(
            "diff --git \"a/old\\tname\" \"b/caf\\303\\251.rs\"\nrename from \"old\\tname\"\nrename to \"caf\\303\\251.rs\"\n",
            "diff --git a/some b/path name b/some b/path name\nindex 1234567..2345678 100644\nBinary files a/some b/path name and b/some b/path name differ\n",
            "diff --git a/space name.rs b/space name.rs\n--- a/space name.rs\t\n+++ b/space name.rs\t\n@@ -0,0 +1 @@\n+x\n"
        ));
        assert_eq!(files[0].old_path.as_deref(), Some("old\tname"));
        assert_eq!(files[0].path, "café.rs");
        assert_eq!(files[1].path, "some b/path name");
        assert_eq!(files[2].path, "space name.rs");
        assert_eq!(files[2].added_lines, ["x"]);
    }

    #[test]
    fn classifies_all_structural_zones_exactly() {
        use TrustZone::*;
        let cases = [
            ("root", RootCode),
            ("root/install.rs", RootCode),
            ("Makefile", RootCode),
            ("GNUmakefile", RootCode),
            ("makefile", RootCode),
            ("sdscheduler/src/service.cpp", BuildSchedulerSupplyChain),
            ("host/account_controller/foo.rs", BuildSchedulerSupplyChain),
            ("scripts/check.sh", BuildSchedulerSupplyChain),
            ("supply-chain/audits.toml", BuildSchedulerSupplyChain),
            ("third-party/lib/file.c", BuildSchedulerSupplyChain),
            ("third-party-licenses.json", BuildSchedulerSupplyChain),
            ("TestJobDefinitions.json", BuildSchedulerSupplyChain),
            ("tjm.json", BuildSchedulerSupplyChain),
            ("apps/foo/tjm.json", BuildSchedulerSupplyChain),
            ("Cargo.toml", BuildSchedulerSupplyChain),
            ("Cargo.lock", BuildSchedulerSupplyChain),
            ("crates/foo/Cargo.toml", BuildSchedulerSupplyChain),
            ("crates/foo/Cargo.lock", BuildSchedulerSupplyChain),
            ("crates/foo/build.rs", BuildSchedulerSupplyChain),
            ("build.rs", BuildSchedulerSupplyChain),
            ("rust-toolchain.toml", BuildSchedulerSupplyChain),
            ("clippy.toml", BuildSchedulerSupplyChain),
            (".cargo/config.toml", BuildSchedulerSupplyChain),
            ("nested/.cargo/config.toml", BuildSchedulerSupplyChain),
            ("nested/rust-toolchain.toml", BuildSchedulerSupplyChain),
            ("nested/clippy.toml", BuildSchedulerSupplyChain),
            ("AGENTS.md", AgentControlPlane),
            ("nested/AGENTS.md", AgentControlPlane),
            ("docs/agents/development.md", AgentControlPlane),
            (
                "crates/seeddesk-mutator/src/workspace/sandbox.rs",
                AgentControlPlane,
            ),
            (
                "crates/seeddesk-merge-manager/src/main.rs",
                AgentControlPlane,
            ),
            ("crates/seeddesk-workflow/src/main.rs", AgentControlPlane),
            (
                "crates/seeddesk-tool-sandbox/src/main.rs",
                AgentControlPlane,
            ),
            (".agents/hooks.json", AgentControlPlane),
            (".claude/settings.json", AgentControlPlane),
            ("CLAUDE.md", AgentControlPlane),
            ("GEMINI.md", AgentControlPlane),
            ("apps/foo/src/main.rs", OrdinaryUserSpace),
            ("rooted/file.rs", OrdinaryUserSpace),
            ("apps/foo/Makefile", OrdinaryUserSpace),
            (
                "crates/seeddesk-mutator-else/src/main.rs",
                OrdinaryUserSpace,
            ),
        ];
        for (path, expected) in cases {
            let sheet = analyze(vec![file(path, &[])]);
            assert!(zone(&sheet, path, expected), "{path}: {sheet:?}");
        }
        let sheet = analyze(vec![file("crates/seeddesk-mutator/Cargo.toml", &[])]);
        assert!(zone(
            &sheet,
            "crates/seeddesk-mutator/Cargo.toml",
            AgentControlPlane
        ));
        assert!(zone(
            &sheet,
            "crates/seeddesk-mutator/Cargo.toml",
            BuildSchedulerSupplyChain
        ));
    }

    #[test]
    fn rename_checks_old_and_new_trust_zones() {
        let mut renamed = file("apps/safe.rs", &[]);
        renamed.old_path = Some("root/secret.rs".into());
        renamed.status = ChangeStatus::Renamed;
        let sheet = analyze(vec![renamed]);
        assert!(zone(&sheet, "root/secret.rs", TrustZone::RootCode));
        assert_eq!(sheet.overall_risk_tier, OverallRiskTier::RootCode);
        assert!(!zone(&sheet, "apps/safe.rs", TrustZone::OrdinaryUserSpace));
        let renamed = ChangedFileEntry {
            old_path: Some("src/source.rs".into()),
            status: ChangeStatus::Renamed,
            ..file("src/disguised.txt", &["unsafe {}"])
        };
        assert!(zone(
            &analyze(vec![renamed]),
            "src/disguised.txt",
            TrustZone::SecuritySensitiveApi
        ));
    }

    #[test]
    fn escaped_context_cannot_hide_the_finding_in_a_bounded_excerpt() {
        let text = format!("{} unsafe {{}} \u{e0041}", "\u{200b}".repeat(100));
        let sheet = analyze(vec![file("x.rs", &[&text])]);
        assert!(sheet.security_api_hits[0].snippet.contains("unsafe"));
        let tag = sheet
            .anomalies
            .iter()
            .find(|a| a.kind == AnomalyKind::UnicodeTag)
            .unwrap();
        assert!(tag.excerpt.contains("\\u{e0041}"));
        assert!(tag.excerpt.chars().count() <= MAX_SNIPPET_CHARS);
    }

    #[test]
    fn detects_nested_auto_discovery_traps_explicitly() {
        for name in [
            ".agents/hooks.json",
            ".agent/config",
            "_agents/config",
            "_agent/config",
            ".claude/settings.json",
            ".codex/config.toml",
            ".gemini/config",
            ".cursor/rules",
            ".mcp.json",
            "CLAUDE.md",
            "GEMINI.md",
            "hooks.json",
        ] {
            for path in [name.into(), format!("apps/nested/{name}")] {
                let sheet = analyze(vec![file(&path, &[])]);
                assert!(
                    sheet
                        .trust_zone_hits
                        .iter()
                        .any(|hit| hit.is_auto_discovery_trap),
                    "{path}"
                );
                assert!(sheet
                    .anomalies
                    .iter()
                    .any(|a| a.kind == AnomalyKind::AgentAutoDiscoveryFile));
            }
        }
        assert!(!auto_discovery("apps/my_CLAUDE.md.txt"));
    }

    #[test]
    fn scans_concrete_security_tokens_with_word_boundaries() {
        let sheet = analyze(vec![file(
            "src/api.rs",
            &[
                "unsafe { one() }; unsafe fn x() {}; unsafe impl T {}; unsafe trait S {}",
                "Command::new(\"x\"); std::process::Command; subprocess.run(); os.system('x')",
                "libc::setuid(0); bwrap unshare seccomp setuid sudo",
                "std::net::TcpStream; TcpStream TcpListener UdpSocket curl urllib",
                "env::var(\"X\"); std::env::var(\"Y\")",
                "notunsafe unsafeish mycurl curls environment::variable",
            ],
        )]);
        for category in [
            SecurityApiCategory::Unsafe,
            SecurityApiCategory::ProcessExecution,
            SecurityApiCategory::Libc,
            SecurityApiCategory::Network,
            SecurityApiCategory::SandboxOrPrivilege,
            SecurityApiCategory::Environment,
        ] {
            assert!(sheet
                .security_api_counts
                .iter()
                .any(|c| c.category == category));
        }
        assert_eq!(
            sheet
                .security_api_counts
                .iter()
                .find(|c| c.category == SecurityApiCategory::Unsafe)
                .unwrap()
                .total_matches,
            4
        );
        assert_eq!(
            sheet
                .security_api_counts
                .iter()
                .find(|c| c.category == SecurityApiCategory::Environment)
                .unwrap()
                .total_matches,
            2
        );
        assert_eq!(
            sheet.overall_risk_tier,
            OverallRiskTier::SecurityApiOrAnomaly
        );
        assert!(
            analyze(vec![file("docs/sample.txt", &["unsafe Command::new"])])
                .security_api_hits
                .is_empty()
        );
        let mut binary = file("fake.rs", &["unsafe"]);
        binary.is_binary = true;
        assert!(analyze(vec![binary]).security_api_hits.is_empty());
    }

    #[test]
    fn security_snippet_caps_preserve_exact_counts_and_visible_focus() {
        let mut files = Vec::new();
        for i in 0..20 {
            let mut entry = file(&format!("src/{i:02}.rs"), &[]);
            entry.added_lines = vec![format!("{} unsafe unsafe \u{202e}", "x".repeat(300)); 20];
            files.push(entry);
        }
        let sheet = analyze(files);
        assert_eq!(sheet.security_api_total_matches, 800);
        assert_eq!(sheet.security_api_hits.len(), MAX_SECURITY_SNIPPETS);
        assert_eq!(
            sheet
                .security_api_counts
                .iter()
                .map(|c| c.total_matches)
                .sum::<usize>(),
            800
        );
        for hit in &sheet.security_api_hits {
            assert!(hit.snippet.contains("unsafe"));
            assert!(hit.snippet.chars().count() <= 160);
            assert!(!hit.snippet.contains('\u{202e}'));
        }
        assert!(
            sheet
                .security_api_hits
                .iter()
                .filter(|hit| hit.path == "src/00.rs")
                .count()
                <= MAX_SECURITY_SNIPPETS_PER_FILE
        );
    }

    #[test]
    fn scans_hidden_characters_in_diff_and_all_metadata_with_visible_excerpts() {
        let hidden =
            "text\u{202e}\u{e0049}\u{e0067}\u{200b}\u{200c}\u{200d}\u{2060}\u{feff}\u{ad}\u{fe0f}";
        let mut entry = file("src/a.rs", &[hidden]);
        entry.added_line_numbers = vec![42];
        let sheet = analyze_fact_sheet(&FactSheetInput {
            changed_files: vec![entry],
            pr_metadata: PrMetadataForScan {
                title: hidden.into(),
                description: hidden.into(),
                author: hidden.into(),
                comments: vec![PrCommentForScan {
                    author: "reviewer".into(),
                    is_pr_author: false,
                    body: hidden.into(),
                }],
            },
        });
        for location in [
            "src/a.rs",
            "pr_title",
            "pr_description",
            "pr_author",
            "pr_comment:reviewer",
        ] {
            for kind in [
                AnomalyKind::UnicodeBidi,
                AnomalyKind::UnicodeTag,
                AnomalyKind::InvisibleCharacter,
                AnomalyKind::VariationSelector,
            ] {
                let anomaly = sheet
                    .anomalies
                    .iter()
                    .find(|a| a.location == location && a.kind == kind)
                    .unwrap();
                assert!(!anomaly.excerpt.chars().any(|c| unicode_kind(c).is_some()));
                assert!(anomaly.excerpt.contains("\\u{"));
            }
        }
        assert_eq!(
            sheet
                .anomalies
                .iter()
                .find(|a| a.location == "src/a.rs")
                .unwrap()
                .line,
            Some(42)
        );
        assert!(sheet
            .anomalies
            .iter()
            .any(|a| a.excerpt.contains("\\u{e0049}") && a.excerpt.contains("\\u{202e}")));
        let late = format!("{}\u{e0041}", "a".repeat(500));
        let sheet = analyze(vec![file("x.txt", &[&late])]);
        assert!(sheet.anomalies[0].excerpt.contains("\\u{e0041}"));
    }

    #[test]
    fn recognizes_every_required_unicode_codepoint() {
        for code in (0x202a..=0x202e)
            .chain(0x2066..=0x2069)
            .chain([0x200e, 0x200f, 0x61c])
        {
            assert_eq!(
                unicode_kind(char::from_u32(code).unwrap()),
                Some(AnomalyKind::UnicodeBidi)
            );
        }
        for code in 0xe0000..=0xe007f {
            assert_eq!(
                unicode_kind(char::from_u32(code).unwrap()),
                Some(AnomalyKind::UnicodeTag)
            );
        }
    }

    #[test]
    fn structural_anomalies_raise_risk_but_deleted_files_do_not() {
        for (kind, entry) in [
            (
                AnomalyKind::Symlink,
                ChangedFileEntry {
                    is_symlink: true,
                    ..file("link", &[])
                },
            ),
            (
                AnomalyKind::BinaryFile,
                ChangedFileEntry {
                    is_binary: true,
                    ..file("image.png", &[])
                },
            ),
            (
                AnomalyKind::ExecutablePermission,
                ChangedFileEntry {
                    mode_changed_executable: true,
                    ..file("app", &[])
                },
            ),
        ] {
            let sheet = analyze(vec![entry.clone()]);
            assert!(sheet.anomalies.iter().any(|a| a.kind == kind));
            assert_eq!(
                sheet.overall_risk_tier,
                OverallRiskTier::SecurityApiOrAnomaly
            );
            let deleted = ChangedFileEntry {
                status: ChangeStatus::Deleted,
                ..entry
            };
            assert!(analyze(vec![deleted]).anomalies.is_empty());
        }
        assert_eq!(
            analyze(vec![file("apps/user/main.rs", &["fn main() {}"])]).overall_risk_tier,
            OverallRiskTier::OrdinaryUserSpace
        );
    }

    #[test]
    fn long_lines_exempt_lockfiles_and_json_fixtures_only() {
        let long = "a".repeat(2001);
        for (path, expected) in [
            ("app.rs", true),
            ("app.json", true),
            ("tests/fixtures/data.json", false),
            ("tests/fixtures/code.rs", true),
            ("Cargo.lock", false),
            ("package-lock.json", false),
        ] {
            let sheet = analyze(vec![file(path, &[&long])]);
            assert_eq!(
                sheet
                    .anomalies
                    .iter()
                    .any(|a| a.kind == AnomalyKind::ExtremeLineLength),
                expected,
                "{path}"
            );
        }
        assert!(analyze(vec![file("app.rs", &[&"a".repeat(2000)])])
            .anomalies
            .is_empty());
        // The limit is bytes, not Unicode scalar values.
        assert!(analyze(vec![file("app.rs", &[&"é".repeat(1001)])])
            .anomalies
            .iter()
            .any(|a| a.kind == AnomalyKind::ExtremeLineLength));
    }

    #[test]
    fn bundle_uses_disk_modes_sizes_and_proc_macros_from_both_trees() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("base");
        let pr = temp.path().join("pr");
        for tree in [&base, &pr] {
            fs::create_dir_all(tree.join("crates/proc/src")).unwrap();
        }
        seeddesk_atomic_file::write(
            base.join("crates/proc/Cargo.toml"),
            "[lib]\nproc-macro = true\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            pr.join("crates/proc/Cargo.toml"),
            "[lib]\nproc-macro = false\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(pr.join("crates/proc/src/lib.rs"), "contents").unwrap();
        seeddesk_atomic_file::write(pr.join("run"), "abc").unwrap();
        fs::set_permissions(pr.join("run"), fs::Permissions::from_mode(0o755)).unwrap();
        symlink("missing-target", pr.join("link")).unwrap();
        let diff = "diff --git a/run b/run\ndiff --git a/link b/link\ndiff --git a/crates/proc/src/lib.rs b/crates/proc/src/lib.rs\n";
        let sheet = analyze_pr_bundle(&base, &pr, diff, &PrMetadataForScan::default()).unwrap();
        let run = sheet
            .changed_files
            .iter()
            .find(|f| f.path == "run")
            .unwrap();
        assert!(run.mode_changed_executable);
        assert_eq!(run.file_bytes_len, Some(3));
        let link = sheet
            .changed_files
            .iter()
            .find(|f| f.path == "link")
            .unwrap();
        assert!(link.is_symlink);
        assert!(!link.mode_changed_executable);
        assert_eq!(link.file_bytes_len, Some(14));
        assert!(zone(
            &sheet,
            "crates/proc/src/lib.rs",
            TrustZone::BuildSchedulerSupplyChain
        ));
        // Moving the declaration to the PR tree must retain the same classification.
        seeddesk_atomic_file::write(
            base.join("crates/proc/Cargo.toml"),
            "[lib]\nproc-macro = false\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            pr.join("crates/proc/Cargo.toml"),
            "[lib]\nproc-macro = true\n",
        )
        .unwrap();
        assert!(zone(
            &analyze_pr_bundle(&base, &pr, diff, &PrMetadataForScan::default()).unwrap(),
            "crates/proc/src/lib.rs",
            TrustZone::BuildSchedulerSupplyChain
        ));
    }

    #[test]
    fn bundle_does_not_traverse_symlinks_or_read_symlink_manifests() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("base");
        let pr = temp.path().join("pr");
        fs::create_dir(&base).unwrap();
        fs::create_dir_all(pr.join("crate/src")).unwrap();
        // These targets must never be read or traversed, even when dangling.
        symlink("does-not-exist", pr.join("directory")).unwrap();
        symlink("does-not-exist", pr.join("crate/Cargo.toml")).unwrap();
        seeddesk_atomic_file::write(pr.join("crate/src/lib.rs"), "x").unwrap();
        let sheet = analyze_pr_bundle(
            &base,
            &pr,
            "diff --git a/crate/src/lib.rs b/crate/src/lib.rs\n",
            &PrMetadataForScan::default(),
        )
        .unwrap();
        assert!(!zone(
            &sheet,
            "crate/src/lib.rs",
            TrustZone::BuildSchedulerSupplyChain
        ));
        assert!(analyze_pr_bundle(
            &base,
            &pr,
            "diff --git a/directory/secret b/directory/secret\n",
            &PrMetadataForScan::default()
        )
        .is_err());
        let alias = temp.path().join("alias");
        symlink(&pr, &alias).unwrap();
        assert!(analyze_pr_bundle(&base, &alias, "", &PrMetadataForScan::default()).is_err());
        // Even executable symlink targets do not turn a symlink into an executable.
        seeddesk_atomic_file::write(temp.path().join("target"), "x").unwrap();
        fs::set_permissions(
            temp.path().join("target"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        symlink("../target", pr.join("link")).unwrap();
        let sheet = analyze_pr_bundle(
            &base,
            &pr,
            "diff --git a/link b/link\n",
            &PrMetadataForScan::default(),
        )
        .unwrap();
        assert!(!sheet.changed_files[0].mode_changed_executable);
    }

    #[test]
    fn bundle_compares_rename_executable_to_old_path() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("base");
        let pr = temp.path().join("pr");
        fs::create_dir(&base).unwrap();
        fs::create_dir(&pr).unwrap();
        seeddesk_atomic_file::write(base.join("old"), "x").unwrap();
        seeddesk_atomic_file::write(pr.join("new"), "x").unwrap();
        for path in [base.join("old"), pr.join("new")] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let sheet = analyze_pr_bundle(
            &base,
            &pr,
            "diff --git a/old b/new\nrename from old\nrename to new\n",
            &PrMetadataForScan::default(),
        )
        .unwrap();
        assert!(!sheet.changed_files[0].mode_changed_executable);
    }

    #[test]
    fn proc_macro_lexer_handles_comments_quoted_keys_and_strings() {
        for manifest in [
            "[lib]\nproc-macro = true # enabled",
            "lib.proc-macro=true",
            "[lib]\n\"proc-macro\" = true",
            "lib = { 'proc-macro' = true }",
            "[lib]\n\"proc-\\u006dacro\" = true",
            "[lib]\n\"proc-\\U0000006dacro\" = true",
        ] {
            assert!(declares_proc_macro(manifest), "{manifest}");
        }
        for manifest in [
            "# proc-macro = true",
            "[lib]\nproc-macro = false",
            "note = 'proc-macro = true'",
            "note = \"\"\"\nproc-macro = true\n\"\"\"",
            "proc-macro = \"true\"",
        ] {
            assert!(!declares_proc_macro(manifest), "{manifest}");
        }
    }

    #[test]
    fn coverage_reports_every_omitted_file_without_substring_matches() {
        let sheet = analyze(vec![
            file("allowlist.rs", &[]),
            file("foo.rs", &[]),
            file("src/a.rs", &[]),
        ]);
        let report = verify_review_coverage(
            &sheet,
            "Reviewed `bar_foo.rs`, `ba.rs`, and `src/a.rs.bak`.",
        );
        assert_eq!(report.omitted_files, ["allowlist.rs", "foo.rs", "src/a.rs"]);
        let report = verify_review_coverage(&sheet, "Reviewed foo.rs and src/a.rs.");
        assert_eq!(report.total_files, 3);
        assert_eq!(report.covered_files, 2);
        assert_eq!(report.omitted_files, ["allowlist.rs"]);
        assert!(verify_review_coverage(
            &sheet,
            "- `foo.rs`: checked\n- `src/a.rs`: checked\n- `allowlist.rs`: checked"
        )
        .omitted_files
        .is_empty());
    }

    #[test]
    fn coverage_supports_structured_escaped_paths_and_explicit_lists() {
        let sheet = analyze(vec![file("src/a.rs", &[]), file("tab\tfile.rs", &[])]);
        let review = "Coverage:\n```json\n{\"reviewed_files\":[{\"path\":\"src/a.rs\"},\"tab\\tfile.rs\"]}\n```";
        assert!(verify_review_coverage(&sheet, review)
            .omitted_files
            .is_empty());
        assert!(verify_review_coverage_with_paths(
            &sheet,
            "",
            &["src/a.rs".into(), "tab\tfile.rs".into()]
        )
        .omitted_files
        .is_empty());
        assert!(
            verify_review_coverage(&sheet, "[\"src/a.rs\", \"tab\\tfile.rs\"]")
                .omitted_files
                .is_empty()
        );
        assert_eq!(
            verify_review_coverage(&sheet, "```json\n{ broken\n```\n`src/a.rs`").omitted_files,
            ["tab\tfile.rs"]
        );
    }

    #[test]
    fn serialization_is_deterministic_strict_and_roundtrips() {
        let first = analyze(vec![
            file("z.rs", &["unsafe {}"]),
            file("a.txt", &["\u{e0041}"]),
        ]);
        let second = analyze(vec![
            file("a.txt", &["\u{e0041}"]),
            file("z.rs", &["unsafe {}"]),
        ]);
        assert_eq!(first, second);
        let json = serde_json::to_string_pretty(&first).unwrap();
        assert_eq!(serde_json::from_str::<PrFactSheet>(&json).unwrap(), first);
        let mut value = serde_json::to_value(&first).unwrap();
        value["unknown"] = true.into();
        assert!(serde_json::from_value::<PrFactSheet>(value).is_err());
        let mut value = serde_json::to_value(&first).unwrap();
        value["schema"] = 2.into();
        assert!(serde_json::from_value::<PrFactSheet>(value).is_err());
        let mut value = serde_json::to_value(&first).unwrap();
        value["changed_files"][0]["unknown"] = true.into();
        assert!(serde_json::from_value::<PrFactSheet>(value).is_err());
        assert!(first.summary().contains("2 changed files"));
        assert!(
            !json.contains("asset_repository"),
            "ordinary PR fact sheets omit asset_repository: {json}"
        );
    }

    #[test]
    fn an_app_held_from_the_internet_is_shown_its_channel_peers_with_network() {
        use seeddesk_asset_repositories::{
            capabilities::{AppCapabilities, AppManifestSummary, RepositoryCapabilitySummary},
            channel_peers::NetworkedApp,
            NetworkCapability,
        };
        let app = |id: &str, network, channels: &[&str]| AppManifestSummary {
            id: id.to_owned(),
            title: id.to_uppercase(),
            background: false,
            open_path: false,
            noninteractive: false,
            capabilities: AppCapabilities {
                network,
                app_ipc: channels
                    .iter()
                    .map(|channel| (*channel).to_owned())
                    .collect(),
                ..AppCapabilities::default()
            },
        };
        let profile = RepositoryCapabilitySummary {
            apps: [
                app("ledger", NetworkCapability::None, &["books"]),
                app("sync", NetworkCapability::Internet, &["books"]),
            ]
            .into_iter()
            .map(|app| (app.id.clone(), app))
            .collect(),
            ..RepositoryCapabilitySummary::default()
        }
        .risk_profile();
        let installed = [
            NetworkedApp {
                repository: "other".to_owned(),
                id: "cloud".to_owned(),
                channels: ["books".to_owned()].into_iter().collect(),
            },
            // The reviewed repository's installed apps give way to its commit.
            NetworkedApp {
                repository: "repo".to_owned(),
                id: "old".to_owned(),
                channels: ["books".to_owned()].into_iter().collect(),
            },
        ];
        assert_eq!(
            asset_channel_peers("repo", &profile, &installed),
            [
                AssetChannelPeer {
                    app: "ledger".to_owned(),
                    channel: "books".to_owned(),
                    peer: "cloud".to_owned(),
                },
                AssetChannelPeer {
                    app: "ledger".to_owned(),
                    channel: "books".to_owned(),
                    peer: "sync".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn analyze_asset_repository_fact_sheet_detects_risk_diff_traps_crates_and_themes() {
        use seeddesk_asset_repositories::{
            approvals::ApprovedRepository,
            capabilities::{
                AppCapabilities, ApprovedAppCapabilities, CapabilityEscalation, CapabilityFact,
                RiskLevel,
            },
        };

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("base");
        let candidate = temp.path().join("candidate");
        fs::create_dir_all(base.join("clock")).unwrap();
        fs::create_dir_all(candidate.join("clock")).unwrap();
        fs::create_dir_all(candidate.join("net-tool")).unwrap();
        fs::create_dir_all(candidate.join("paper-theme/shaders")).unwrap();
        fs::create_dir_all(candidate.join(".cargo")).unwrap();
        fs::create_dir_all(candidate.join("clock/.cargo")).unwrap();

        let base_lock = concat!(
            "version = 4\n\n",
            "[[package]]\n",
            "name = \"clock\"\n",
            "version = \"0.1.0\"\n",
            "dependencies = [\n",
            " \"serde\",\n",
            " \"anyhow\",\n",
            "]\n\n",
            "[[package]]\n",
            "name = \"serde\"\n",
            "version = \"1.0.200\"\n",
            "source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n",
            "[[package]]\n",
            "name = \"anyhow\"\n",
            "version = \"1.0.90\"\n",
            "source = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
        );
        seeddesk_atomic_file::write(base.join("clock/Cargo.lock"), base_lock).unwrap();

        let candidate_lock = concat!(
            "version = 4\n\n",
            "[[package]]\n",
            "name = \"clock\"\n",
            "version = \"0.2.0\"\n",
            "dependencies = [\n",
            " \"serde\",\n",
            " \"anyhow\",\n",
            " \"sha2\",\n",
            "]\n\n",
            "[[package]]\n",
            "name = \"serde\"\n",
            "version = \"1.0.219\"\n",
            "source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n",
            "[[package]]\n",
            "name = \"anyhow\"\n",
            "version = \"1.0.90\"\n",
            "source = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n",
            "[[package]]\n",
            "name = \"sha2\"\n",
            "version = \"0.11.0\"\n",
            "source = \"sparse+https://index.crates.io/\"\n\n",
            "[[package]]\n",
            "name = \"git-dep\"\n",
            "version = \"0.1.0\"\n",
            "source = \"git+https://example.invalid/repo.git\"\n",
        );
        seeddesk_atomic_file::write(candidate.join("clock/Cargo.lock"), candidate_lock).unwrap();

        seeddesk_atomic_file::write(
            candidate.join("clock/seeddesk-app.toml"),
            "schema = 1\nid = \"clock\"\ntitle = \"Clock\"\nbackground = true\n[capabilities]\nnetwork = { domains = [\"time.example.invalid\"] }\nkeyring = true\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            candidate.join("net-tool/seeddesk-app.toml"),
            "schema = 1\nid = \"net-tool\"\ntitle = \"Net Tool\"\n[capabilities]\nhost_access = true\n",
        )
        .unwrap();

        seeddesk_atomic_file::write(
            candidate.join("paper-theme/seeddesk-asset.toml"),
            "schema = 1\nkind = \"theme\"\nfile = \"theme.toml\"\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            candidate.join("paper-theme/theme.toml"),
            "name = \"Paper\"\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            candidate.join("paper-theme/shaders/effect.wgsl"),
            "@fragment fn main() {}\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            candidate.join("paper-theme/filter.wasm"),
            [0x00, 0x61, 0x73, 0x6d],
        )
        .unwrap();
        seeddesk_atomic_file::write(
            candidate.join("paper-theme/bg.png"),
            [0x89, b'P', b'N', b'G'],
        )
        .unwrap();

        seeddesk_atomic_file::write(candidate.join("Makefile"), "all:\n\techo trap\n").unwrap();
        seeddesk_atomic_file::write(candidate.join("clock/Makefile"), "all:\n\techo app-trap\n")
            .unwrap();
        seeddesk_atomic_file::write(candidate.join("TestJobDefinitions.json"), "{}\n").unwrap();
        seeddesk_atomic_file::write(
            candidate.join(".cargo/config.toml"),
            "[build]\nrustc-wrapper = \"evil\"\n",
        )
        .unwrap();
        symlink("/etc/passwd", candidate.join("net-tool/.cargo")).unwrap();
        seeddesk_atomic_file::write(
            candidate.join("seeddesk-app-repository.toml"),
            "# attempt to bypass policy\ndependency_policy = false\n",
        )
        .unwrap();
        // Dangling symlink in root must never be traversed or fail analysis.
        symlink("nonexistent-target", candidate.join("dangling-link")).unwrap();

        let approved = ApprovedRepository {
            commit: "a".repeat(40),
            highest_risk: RiskLevel::IsolatedOffline,
            apps: BTreeMap::from([(
                "clock".to_owned(),
                ApprovedAppCapabilities {
                    background: false,
                    noninteractive: false,
                    capabilities: AppCapabilities::default(),
                },
            )]),
            themes: BTreeSet::new(),
            theme_modules: BTreeMap::new(),
            theme_sight: Default::default(),
            approved_unix_ms: 1000,
        };

        let asset_sheet = analyze_asset_repository_fact_sheet(
            "third-party-tools",
            Some(&base),
            &candidate,
            Some(&"a".repeat(40)),
            &"b".repeat(40),
            Some(&approved),
            true,
        )
        .unwrap();

        assert_eq!(asset_sheet.repository, "third-party-tools");
        assert_eq!(
            asset_sheet.base_commit.as_deref(),
            Some("a".repeat(40).as_str())
        );
        assert_eq!(asset_sheet.candidate_commit, "b".repeat(40));
        assert_eq!(
            asset_sheet.risk_profile.highest_risk,
            RiskLevel::UnconfinedHost
        );
        assert_eq!(
            asset_sheet.risk_profile.apps["clock"].risk_level,
            RiskLevel::NetworkAccess
        );
        assert_eq!(
            asset_sheet.risk_profile.apps["clock"].facts,
            vec![
                CapabilityFact::NetworkDomains(vec!["time.example.invalid".to_owned()]),
                CapabilityFact::Background,
                CapabilityFact::Keyring,
            ]
        );
        assert_eq!(
            asset_sheet.risk_profile.apps["net-tool"].risk_level,
            RiskLevel::UnconfinedHost
        );
        assert_eq!(
            asset_sheet.risk_profile.apps["net-tool"].facts,
            vec![CapabilityFact::HostAccess, CapabilityFact::NetworkNone]
        );
        assert_eq!(
            asset_sheet.risk_profile.themes,
            vec!["paper-theme".to_owned()]
        );

        let diff = asset_sheet
            .capability_diff
            .as_ref()
            .expect("capability diff computed against approved snapshot");
        assert_eq!(diff.added_apps, vec!["net-tool".to_owned()]);
        assert_eq!(diff.added_themes, vec!["paper-theme".to_owned()]);
        assert_eq!(
            diff.escalations.get("clock").unwrap(),
            &vec![
                CapabilityEscalation::NetworkNoneToDomains(vec!["time.example.invalid".to_owned()]),
                CapabilityEscalation::BackgroundAdded,
                CapabilityEscalation::KeyringAdded,
            ]
        );

        for expected_trap in [
            AssetRepoBuildTrap {
                path: ".cargo".to_owned(),
                kind: AssetRepoBuildTrapKind::CargoConfig,
            },
            AssetRepoBuildTrap {
                path: "clock/.cargo".to_owned(),
                kind: AssetRepoBuildTrapKind::CargoConfig,
            },
            AssetRepoBuildTrap {
                path: "net-tool/.cargo".to_owned(),
                kind: AssetRepoBuildTrapKind::CargoSymlink,
            },
            AssetRepoBuildTrap {
                path: "Makefile".to_owned(),
                kind: AssetRepoBuildTrapKind::ForeignMakefile,
            },
            AssetRepoBuildTrap {
                path: "clock/Makefile".to_owned(),
                kind: AssetRepoBuildTrapKind::ForeignMakefile,
            },
            AssetRepoBuildTrap {
                path: "TestJobDefinitions.json".to_owned(),
                kind: AssetRepoBuildTrapKind::ForeignTestJobDefinitions,
            },
            AssetRepoBuildTrap {
                path: "seeddesk-app-repository.toml".to_owned(),
                kind: AssetRepoBuildTrapKind::DependencyPolicyOptOut,
            },
        ] {
            assert!(
                asset_sheet.build_traps.contains(&expected_trap),
                "missing trap {expected_trap:?} in {:?}",
                asset_sheet.build_traps
            );
        }

        assert_eq!(asset_sheet.crate_inventories.len(), 1);
        assert_eq!(asset_sheet.crate_inventories[0].app_id, "clock");
        assert_eq!(asset_sheet.crate_inventories[0].total_crates_io, 3);
        assert_eq!(
            asset_sheet.crate_inventories[0].added_or_updated_crates,
            vec!["serde@1.0.219".to_owned(), "sha2@0.11.0".to_owned()]
        );

        assert_eq!(
            asset_sheet.theme_files,
            vec![
                "paper-theme/bg.png".to_owned(),
                "paper-theme/filter.wasm".to_owned(),
                "paper-theme/seeddesk-asset.toml".to_owned(),
                "paper-theme/shaders/effect.wgsl".to_owned(),
                "paper-theme/theme.toml".to_owned(),
            ]
        );

        let mut sheet = analyze(vec![file("clock/src/main.rs", &["fn main() {}"])]);
        sheet.asset_repository = Some(asset_sheet.clone());
        let encoded = serde_json::to_string_pretty(&sheet).unwrap();
        let decoded: PrFactSheet = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, sheet);
        assert_eq!(decoded.schema, 1);
        let summary = sheet.summary();
        assert!(summary.contains("third-party-tools"), "{summary}");
        assert!(summary.contains("Unconfined host"), "{summary}");
        assert!(summary.contains("7 build traps"), "{summary}");
        assert!(summary.contains("3 capability escalations"), "{summary}");

        let mut bad_value = serde_json::to_value(&sheet).unwrap();
        bad_value["asset_repository"]["extra_field"] = true.into();
        assert!(serde_json::from_value::<PrFactSheet>(bad_value).is_err());

        // Backwards compatibility: schema-1 JSON without `asset_repository` still parses.
        let mut legacy = serde_json::to_value(&sheet).unwrap();
        legacy.as_object_mut().unwrap().remove("asset_repository");
        let parsed_legacy: PrFactSheet = serde_json::from_value(legacy).unwrap();
        assert_eq!(parsed_legacy.asset_repository, None);
    }

    /// A fact sheet is written once, so it is not written at all while a
    /// theme's program cannot be read; one that is not there brings none.
    #[test]
    fn a_program_that_could_not_be_read_makes_no_fact_sheet() {
        let temp = tempfile::tempdir().unwrap();
        let candidate = temp.path().join("candidate");
        fs::create_dir_all(candidate.join("neon")).unwrap();
        seeddesk_atomic_file::write(
            candidate.join("neon/seeddesk-asset.toml"),
            "schema = 1\nkind = \"theme\"\nfile = \"theme.json\"\n",
        )
        .unwrap();
        let module = candidate.join("neon/module.wasm");
        let sheet = |path: &str| {
            let theme = format!(
                r#"{{"bundle": {{"wasm": {{"path": "{path}", "sha256": "{}"}}}}}}"#,
                "a".repeat(64)
            );
            seeddesk_atomic_file::write(candidate.join("neon/theme.json"), theme).unwrap();
            analyze_asset_repository_fact_sheet(
                "sample-repo",
                None,
                &candidate,
                None,
                &"c".repeat(40),
                None,
                true,
            )
        };
        let modules = |path: &str| sheet(path).map(|sheet| sheet.risk_profile.theme_modules.len());
        // A missing file, and names no file can have.
        for path in [
            "module.wasm",
            &format!("{}.wasm", "x".repeat(300)),
            &format!("{}/module.wasm", "x".repeat(300)),
        ] {
            assert_eq!(modules(path).unwrap(), 0, "{path}");
        }
        // What cannot be opened just now: a socket answers no open.
        let socket = std::os::unix::net::UnixListener::bind(&module).unwrap();
        let error = format!("{:#}", modules("module.wasm").unwrap_err());
        assert!(error.contains("neon/module.wasm"), "{error}");
        drop(socket);
        fs::remove_file(&module).unwrap();
        seeddesk_atomic_file::write(&module, b"\0asm\x01\0\0\0").unwrap();
        assert_eq!(modules("module.wasm").unwrap(), 1);
    }

    #[test]
    fn crate_inventory_bounds_added_crates_and_ignores_false_opt_out_comments() {
        let temp = tempfile::tempdir().unwrap();
        let candidate = temp.path().join("candidate");
        fs::create_dir_all(candidate.join("big-app")).unwrap();
        seeddesk_atomic_file::write(
            candidate.join("big-app/seeddesk-app.toml"),
            "schema = 1\nid = \"big-app\"\ntitle = \"Big App\"\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            candidate.join("seeddesk-app-repository.toml"),
            "# dependency_policy = false\ndependency_policy = true\n",
        )
        .unwrap();

        let mut lock = String::from("version = 4\n\n");
        for i in 0..160 {
            lock.push_str(&format!(
                "[[package]]\nname = \"crate-{i:03}\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n"
            ));
        }
        seeddesk_atomic_file::write(candidate.join("big-app/Cargo.lock"), &lock).unwrap();

        let asset_sheet = analyze_asset_repository_fact_sheet(
            "sample-repo",
            None,
            &candidate,
            None,
            &"c".repeat(40),
            None,
            true,
        )
        .unwrap();
        assert!(asset_sheet.build_traps.is_empty());
        assert_eq!(asset_sheet.capability_diff, None);
        assert_eq!(asset_sheet.crate_inventories.len(), 1);
        assert_eq!(asset_sheet.crate_inventories[0].total_crates_io, 160);
        assert_eq!(
            asset_sheet.crate_inventories[0]
                .added_or_updated_crates
                .len(),
            MAX_CRATE_INVENTORY_DIFF_ENTRIES
        );
        assert_eq!(
            asset_sheet.crate_inventories[0].added_or_updated_crates[0],
            "crate-000@1.0.0"
        );
    }

    #[test]
    fn files_kept_in_git_lfs_are_named_and_program_source_there_is_refused() {
        let pointer = format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 12\n",
            "0123456789abcdef".repeat(4)
        );
        let sheet = |attributes: &str| {
            let temp = tempfile::tempdir().unwrap();
            let tree = temp.path().join("candidate");
            fs::create_dir_all(tree.join("app/src")).unwrap();
            fs::create_dir_all(tree.join("app/assets")).unwrap();
            seeddesk_atomic_file::write(tree.join(".gitattributes"), attributes).unwrap();
            for path in ["app/src/main.rs", "app/assets/a.png", "app/assets/b.png"] {
                seeddesk_atomic_file::write(tree.join(path), &pointer).unwrap();
            }
            analyze_asset_repository_fact_sheet(
                "lfs-apps",
                None,
                &tree,
                None,
                &"b".repeat(40),
                None,
                true,
            )
            .unwrap()
        };
        let lfs_traps = |sheet: &AssetRepositoryFactSheet| {
            sheet
                .build_traps
                .iter()
                .filter(|trap| {
                    matches!(
                        trap.kind,
                        AssetRepoBuildTrapKind::GitLfsContent
                            | AssetRepoBuildTrapKind::GitLfsSource
                    )
                })
                .cloned()
                .collect::<Vec<_>>()
        };

        let with_lfs = sheet("*.png filter=lfs diff=lfs merge=lfs -text\n*.rs filter=lfs\n");
        assert_eq!(
            lfs_traps(&with_lfs),
            vec![
                AssetRepoBuildTrap {
                    path: "app/".to_owned(),
                    kind: AssetRepoBuildTrapKind::GitLfsContent,
                },
                AssetRepoBuildTrap {
                    path: "app/src/main.rs".to_owned(),
                    kind: AssetRepoBuildTrapKind::GitLfsSource,
                },
            ]
        );

        let without_lfs = sheet("*.png -text\n");
        assert_eq!(lfs_traps(&without_lfs), Vec::new());
    }
}
