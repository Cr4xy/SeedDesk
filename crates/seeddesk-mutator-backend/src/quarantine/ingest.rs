//! Host-side GitHub pull-request ingestion for Quarantine reviews.
//!
//! All network access and Git operations run exclusively on the host before any
//! quarantined agent starts. Canonical's `.git` directory is never modified:
//! fetches land in a private staging bare repository using read-only object
//! alternates when available, trees are extracted without invoking hooks or
//! `.gitattributes`, and the completed immutable bundle is published atomically.

use std::{
    ffi::OsStr,
    fs::{self, DirBuilder, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            process::CommandExt,
        },
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::Duration,
};

use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::clock::Watchdog;
use seeddesk_wait::Interest;
use serde::{Deserialize, Serialize};

use crate::{
    quarantine::fact_sheet::{analyze_pr_bundle, PrCommentForScan, PrFactSheet, PrMetadataForScan},
    store::{quarantine_bundle_directory, QuarantineSource},
};

const MAX_GITHUB_API_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CURL_STDERR_BYTES: usize = 8 * 1024;
const MAX_GH_TOKEN_OUTPUT_BYTES: usize = 4 * 1024;
const MAX_DIFF_BYTES: usize = 32 * 1024 * 1024;
const MAX_GIT_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
pub(super) const MAX_GIT_STDERR_BYTES: usize = 64 * 1024;
const MAX_TREE_FILES: usize = 50_000;
const MAX_SINGLE_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TREE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SYMLINK_TARGET_BYTES: u64 = 4096;

const MAX_MANIFEST_FILE_BYTES: u64 = 64 * 1024;
const MAX_METADATA_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_FACT_SHEET_FILE_BYTES: u64 = 16 * 1024 * 1024;

const DEFAULT_API_TIMEOUT: Duration = Duration::from_secs(30);
const GH_TOKEN_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const GIT_LOCAL_TIMEOUT: Duration = Duration::from_secs(30);
const GIT_FETCH_TIMEOUT: Duration = Duration::from_secs(120);

const GITHUB_API_WATCHDOG: Watchdog = Watchdog::named("quarantine.github_api");
const GH_AUTH_WATCHDOG: Watchdog = Watchdog::named("quarantine.gh_auth_token");
pub(super) const GIT_INGEST_WATCHDOG: Watchdog = Watchdog::named("quarantine.git_ingest");

pub const BUNDLE_MANIFEST_FILE: &str = "bundle_manifest.json";
pub const BUNDLE_METADATA_FILE: &str = "metadata.json";
pub const BUNDLE_DIFF_FILE: &str = "diff.patch";
pub const BUNDLE_FACT_SHEET_FILE: &str = "fact_sheet.json";
pub const BUNDLE_BASE_TREE_DIR: &str = "base_tree";
pub const BUNDLE_PR_TREE_DIR: &str = "pr_tree";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequestRef {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl PullRequestRef {
    pub fn repository(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    pub fn html_url(&self) -> String {
        format!(
            "https://github.com/{}/{}/pull/{}",
            self.owner, self.repo, self.number
        )
    }

    pub fn git_https_url(&self) -> String {
        format!("https://github.com/{}/{}.git", self.owner, self.repo)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrCommentKind {
    Issue,
    Review,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrBundleComment {
    pub author: String,
    pub is_pr_author: bool,
    pub kind: PrCommentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrBundleMetadata {
    #[serde(deserialize_with = "deserialize_schema_v1")]
    pub schema: u32,
    pub repository: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    pub description: String,
    pub author: String,
    pub base_ref: String,
    pub base_sha: String,
    pub head_sha: String,
    pub fetched_unix_ms: u64,
    pub comments: Vec<PrBundleComment>,
}

impl PrBundleMetadata {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == 1,
            "Unsupported pull request metadata schema."
        );
        validate_plain_field(&self.repository, 256, "pull request repository")?;
        ensure!(self.number > 0, "Pull request number must be positive.");
        validate_plain_field(&self.url, 2048, "pull request URL")?;
        validate_plain_field(&self.base_ref, 256, "pull request base branch")?;
        validate_git_sha(&self.base_sha, "base commit SHA")?;
        validate_git_sha(&self.head_sha, "head commit SHA")?;
        Ok(())
    }

    pub fn to_scan_metadata(&self) -> PrMetadataForScan {
        PrMetadataForScan {
            title: self.title.clone(),
            description: self.description.clone(),
            author: self.author.clone(),
            comments: self
                .comments
                .iter()
                .map(|comment| PrCommentForScan {
                    author: comment.author.clone(),
                    is_pr_author: comment.is_pr_author,
                    body: comment.body.clone(),
                })
                .collect(),
        }
    }

    pub fn to_quarantine_source(&self) -> QuarantineSource {
        QuarantineSource::GitHubPullRequest {
            repository: self.repository.clone(),
            number: self.number,
            url: self.url.clone(),
            head_sha: self.head_sha.clone(),
            base_sha: self.base_sha.clone(),
            fetched_unix_ms: self.fetched_unix_ms,
        }
    }
}

impl From<&PrBundleMetadata> for PrMetadataForScan {
    fn from(metadata: &PrBundleMetadata) -> Self {
        metadata.to_scan_metadata()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleManifest {
    #[serde(deserialize_with = "deserialize_schema_v1")]
    pub schema: u32,
    pub bundle_id: String,
    pub source: QuarantineSource,
    pub created_unix_ms: u64,
    /// Legacy field kept for backwards-compatible deserialization with deny_unknown_fields; always
    /// written false.
    pub has_precheck: bool,
}

impl BundleManifest {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.schema == 1, "Unsupported quarantine bundle schema.");
        crate::validate_chat_identity(&self.bundle_id).context("Invalid quarantine bundle ID")?;
        match &self.source {
            QuarantineSource::GitHubPullRequest {
                repository,
                number,
                url,
                head_sha,
                base_sha,
                ..
            } => {
                validate_plain_field(repository, 256, "pull request repository")?;
                ensure!(*number > 0, "Pull request number must be positive.");
                validate_plain_field(url, 2048, "pull request URL")?;
                validate_git_sha(head_sha, "head commit SHA")?;
                validate_git_sha(base_sha, "base commit SHA")?;
            }
            QuarantineSource::ExternalBundle { label } => {
                validate_plain_field(label, 1024, "external bundle label")?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngestedPrBundle {
    pub bundle_id: String,
    pub bundle_dir: PathBuf,
    pub manifest: BundleManifest,
    pub metadata: PrBundleMetadata,
    pub fact_sheet: PrFactSheet,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedPrBundle {
    pub bundle_dir: PathBuf,
    pub manifest: BundleManifest,
    pub metadata: PrBundleMetadata,
    pub fact_sheet: PrFactSheet,
}

impl LoadedPrBundle {
    pub fn base_tree_dir(&self) -> PathBuf {
        self.bundle_dir.join(BUNDLE_BASE_TREE_DIR)
    }

    pub fn pr_tree_dir(&self) -> PathBuf {
        self.bundle_dir.join(BUNDLE_PR_TREE_DIR)
    }

    pub fn diff_path(&self) -> PathBuf {
        self.bundle_dir.join(BUNDLE_DIFF_FILE)
    }
}

fn deserialize_schema_v1<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<u32, D::Error> {
    let schema = u32::deserialize(deserializer)?;
    if schema != 1 {
        return Err(serde::de::Error::custom(
            "unsupported quarantine bundle schema",
        ));
    }
    Ok(schema)
}

fn validate_plain_field(text: &str, limit: usize, label: &str) -> Result<()> {
    ensure!(
        !text.trim().is_empty() && text.len() <= limit && !text.chars().any(char::is_control),
        "{label} must be nonempty, contain no control characters and fit within {limit} bytes"
    );
    Ok(())
}

pub(super) fn validate_git_sha(sha: &str, label: &str) -> Result<()> {
    ensure!(
        matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{label} must be a 40- or 64-character hexadecimal Git revision"
    );
    Ok(())
}

fn validate_github_slug(slug: &str, label: &str) -> Result<()> {
    ensure!(
        !slug.is_empty() && slug.len() <= 100,
        "GitHub {label} must be 1 to 100 characters long."
    );
    ensure!(
        slug != "." && slug != ".." && !slug.contains(".."),
        "GitHub {label} must not contain parent-directory traversal."
    );
    ensure!(
        slug.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')),
        "GitHub {label} contains unsupported characters."
    );
    Ok(())
}

fn parse_positive_pr_number(text: &str) -> Result<u64> {
    ensure!(
        !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()),
        "Pull request number must contain only digits."
    );
    let number: u64 = text
        .parse()
        .context("Pull request number is too large to represent.")?;
    ensure!(number > 0, "Pull request number must be greater than zero.");
    Ok(number)
}

/// Parse a GitHub origin remote URL into (owner, repo); accepts only
/// https://github.com/<owner>/<repo>(.git) and git@github.com:<owner>/<repo>(.git).
pub fn parse_github_remote_url(remote_url: &str) -> Result<(String, String)> {
    ensure!(
        !remote_url.chars().any(char::is_control),
        "Git remote URL must not contain control characters."
    );
    let trimmed = remote_url.trim();
    let remainder = if let Some(rest) = trimmed.strip_prefix("https://github.com/") {
        rest.strip_suffix('/').unwrap_or(rest)
    } else if let Some(rest) = trimmed.strip_prefix("git@github.com:") {
        rest.strip_suffix('/').unwrap_or(rest)
    } else {
        bail!(
            "Origin remote URL must point to github.com over HTTPS or SSH (git@github.com:owner/repo)."
        );
    };
    let mut parts = remainder.split('/');
    let (Some(owner), Some(raw_repo), None) = (parts.next(), parts.next(), parts.next()) else {
        bail!("GitHub origin remote URL must name exactly owner/repository.");
    };
    let repo = raw_repo.strip_suffix(".git").unwrap_or(raw_repo);
    validate_github_slug(owner, "owner")?;
    validate_github_slug(repo, "repository")?;
    Ok((owner.to_owned(), repo.to_owned()))
}

/// Parse PR refs in 3 forms: https://github.com/<owner>/<repo>/pull/<number> (optional /, /files,
/// /commits, /checks), <owner>/<repo>#<number>, or #<number>/<number> via origin_remote_url.
pub fn parse_pr_reference(input: &str, origin_remote_url: Option<&str>) -> Result<PullRequestRef> {
    ensure!(
        !input.chars().any(char::is_control),
        "Pull request reference must not contain control characters."
    );
    let trimmed = input.trim();
    ensure!(
        !trimmed.is_empty(),
        "Enter a GitHub pull request URL, owner/repo#number, or pull request number."
    );

    if trimmed.contains("://") {
        let Some(rest) = trimmed.strip_prefix("https://github.com/") else {
            bail!("Only https://github.com pull request URLs are supported.");
        };
        ensure!(
            !rest.contains('?') && !rest.contains('#'),
            "Remove query strings and fragments from the GitHub pull request URL."
        );
        let cleaned = rest.strip_suffix('/').unwrap_or(rest);
        let parts: Vec<&str> = cleaned.split('/').collect();
        let (owner, repo, number_text) = match parts.as_slice() {
            [owner, repo, "pull", number] => (*owner, *repo, *number),
            [owner, repo, "pull", number, "files" | "commits" | "checks"] => {
                (*owner, *repo, *number)
            }
            _ => {
                bail!(
                    "Expected a GitHub pull request URL like https://github.com/owner/repo/pull/123."
                );
            }
        };
        validate_github_slug(owner, "owner")?;
        validate_github_slug(repo, "repository")?;
        let number = parse_positive_pr_number(number_text)?;
        return Ok(PullRequestRef {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
        });
    }

    if trimmed.contains('/') {
        let Some((slug, number_text)) = trimmed.split_once('#') else {
            bail!("Expected owner/repo#number (for example, owner/repo#42).");
        };
        let Some((owner, repo)) = slug.split_once('/') else {
            bail!("Expected owner/repo#number (for example, owner/repo#42).");
        };
        ensure!(
            !repo.contains('/') && !number_text.contains('#'),
            "Expected exactly one owner/repo#number reference."
        );
        validate_github_slug(owner, "owner")?;
        validate_github_slug(repo, "repository")?;
        let number = parse_positive_pr_number(number_text)?;
        return Ok(PullRequestRef {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
        });
    }

    let number_text = trimmed.strip_prefix('#').unwrap_or(trimmed);
    let number = parse_positive_pr_number(number_text)?;
    let origin = origin_remote_url.context(
        "A bare pull request number requires a GitHub origin remote. Enter owner/repo#number or a full GitHub PR URL.",
    )?;
    let (owner, repo) = parse_github_remote_url(origin)?;
    Ok(PullRequestRef {
        owner,
        repo,
        number,
    })
}

pub fn read_origin_remote_url(canonical_root: &Path) -> Result<Option<String>> {
    let Ok((_, common)) = crate::resolve_canonical_repository(canonical_root) else {
        return Ok(None);
    };
    let mut command = safe_git_command(&common, None, false);
    command.args(["config", "--get", "remote.origin.url"]);
    let outcome = run_bounded_host_command(
        &mut command,
        None,
        4096,
        MAX_GIT_STDERR_BYTES,
        GIT_INGEST_WATCHDOG,
        GIT_LOCAL_TIMEOUT,
    )
    .context("Read origin remote URL from canonical repository")?;
    if !outcome.status.success() {
        return Ok(None);
    }
    let url = String::from_utf8(outcome.stdout)
        .context("Origin remote URL is not valid UTF-8")?
        .trim()
        .to_owned();
    if url.is_empty() {
        Ok(None)
    } else {
        Ok(Some(url))
    }
}

pub trait GitHubApiTransport {
    fn get_json(&self, path_and_query: &str) -> Result<serde_json::Value>;
}

/// Curl-backed host-only GitHub API transport; optional gh auth token is passed only via
/// curl `--config -` stdin so it never hits /proc/<pid>/cmdline, logs, or errors.
pub struct CurlGitHubApiTransport {
    api_base: String,
    allow_plain_http: bool,
    auth_token: Option<String>,
    max_response_bytes: usize,
    timeout: Duration,
}

impl std::fmt::Debug for CurlGitHubApiTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CurlGitHubApiTransport")
            .field("api_base", &self.api_base)
            .field("allow_plain_http", &self.allow_plain_http)
            .field(
                "auth_token",
                &self.auth_token.as_ref().map(|_| "<redacted>"),
            )
            .field("max_response_bytes", &self.max_response_bytes)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl CurlGitHubApiTransport {
    /// Production transport talking strictly to `https://api.github.com` over TLS 1.2+.
    pub fn github_com() -> Self {
        Self {
            api_base: "https://api.github.com".to_owned(),
            allow_plain_http: false,
            auth_token: detect_gh_auth_token(),
            max_response_bytes: MAX_GITHUB_API_RESPONSE_BYTES,
            timeout: DEFAULT_API_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub fn for_test_loopback(
        base_url: String,
        auth_token: Option<String>,
        max_response_bytes: usize,
    ) -> Result<Self> {
        ensure!(
            base_url.starts_with("http://127.0.0.1:") || base_url.starts_with("http://[::1]:"),
            "Test GitHub API transport must bind to loopback only."
        );
        if let Some(token) = &auth_token {
            ensure!(
                is_safe_curl_header_token(token),
                "Test auth token contains unsafe characters."
            );
        }
        Ok(Self {
            api_base: base_url.trim_end_matches('/').to_owned(),
            allow_plain_http: true,
            auth_token,
            max_response_bytes,
            timeout: Duration::from_secs(10),
        })
    }
}

fn is_safe_curl_header_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 1024
        && token
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'"' && byte != b'\\')
}

/// Look up an optional token via /usr/bin/gh auth token; missing, unauthenticated, or slow
/// gh is non-fatal so public GitHub PRs still ingest without auth.
pub fn detect_gh_auth_token() -> Option<String> {
    let gh = Path::new("/usr/bin/gh");
    if !gh.is_file() {
        return None;
    }
    let mut command = Command::new(gh);
    command
        .args(["auth", "token"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let bound = GH_AUTH_WATCHDOG.within(GH_TOKEN_TIMEOUT);
    let Ok(seeddesk_wait::Bounded::Finished { status, output }) = seeddesk_wait::bounded_output(
        &mut command,
        seeddesk_wait::Output::Stdout,
        MAX_GH_TOKEN_OUTPUT_BYTES,
        &bound,
    ) else {
        return None;
    };
    if !status.success() {
        return None;
    }
    let token = String::from_utf8(output).ok()?.trim().to_owned();
    is_safe_curl_header_token(&token).then_some(token)
}

impl GitHubApiTransport for CurlGitHubApiTransport {
    fn get_json(&self, path_and_query: &str) -> Result<serde_json::Value> {
        ensure!(
            path_and_query.starts_with('/')
                && !path_and_query
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace())
                && !path_and_query.contains('"')
                && !path_and_query.contains('\\'),
            "Invalid GitHub API request path."
        );
        let url = format!("{}{path_and_query}", self.api_base);

        // Pass all headers — especially any Bearer token — exclusively over
        // stdin (`--config -`) so `/proc/<pid>/cmdline` never holds secrets.
        let mut config = String::from(
            "header = \"Accept: application/vnd.github+json\"\n\
             header = \"X-GitHub-Api-Version: 2022-11-28\"\n\
             header = \"User-Agent: SeedDesk-Mutator-Quarantine\"\n",
        );
        if let Some(token) = &self.auth_token {
            ensure!(
                is_safe_curl_header_token(token),
                "GitHub authentication token contains unsupported characters."
            );
            config.push_str("header = \"Authorization: Bearer ");
            config.push_str(token);
            config.push_str("\"\n");
        }

        let mut command = Command::new("/usr/bin/curl");
        command.args(["--silent", "--show-error", "--fail-with-body"]);
        if self.allow_plain_http {
            command.args(["--proto", "=http"]);
        } else {
            command.args(["--proto", "=https", "--tlsv1.2"]);
        }
        let max_time = self.timeout.as_secs().max(1).to_string();
        command
            .args(["--max-time", &max_time, "--config", "-", "--"])
            .arg(&url);

        let outcome = run_bounded_host_command(
            &mut command,
            Some(config.as_bytes()),
            self.max_response_bytes,
            MAX_CURL_STDERR_BYTES,
            GITHUB_API_WATCHDOG,
            self.timeout.saturating_add(Duration::from_secs(5)),
        )
        .map_err(|error| {
            anyhow::anyhow!(
                "Could not fetch GitHub pull request metadata for {path_and_query}: {error}"
            )
        })?;

        if !outcome.status.success() {
            let api_message = serde_json::from_slice::<serde_json::Value>(&outcome.stdout)
                .ok()
                .and_then(|value| {
                    value
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                });
            let stderr_text = String::from_utf8_lossy(&outcome.stderr).trim().to_owned();
            let detail = api_message
                .filter(|msg| !msg.trim().is_empty())
                .or_else(|| (!stderr_text.is_empty()).then_some(stderr_text))
                .unwrap_or_else(|| format!("curl exited with {}", outcome.status));
            bail!(
                "GitHub API request for {path_and_query} failed: {}",
                redact_token(&detail, self.auth_token.as_deref())
            );
        }

        serde_json::from_slice(&outcome.stdout)
            .with_context(|| format!("GitHub API returned invalid JSON for {path_and_query}"))
    }
}

fn redact_token(text: &str, token: Option<&str>) -> String {
    match token {
        Some(secret) if !secret.is_empty() => text.replace(secret, "<redacted>"),
        _ => text.to_owned(),
    }
}

pub fn fetch_pr_metadata(
    pr_ref: &PullRequestRef,
    transport: &dyn GitHubApiTransport,
) -> Result<PrBundleMetadata> {
    let pr_path = format!(
        "/repos/{}/{}/pulls/{}",
        pr_ref.owner, pr_ref.repo, pr_ref.number
    );
    let issue_comments_path = format!(
        "/repos/{}/{}/issues/{}/comments?per_page=100",
        pr_ref.owner, pr_ref.repo, pr_ref.number
    );
    let review_comments_path = format!(
        "/repos/{}/{}/pulls/{}/comments?per_page=100",
        pr_ref.owner, pr_ref.repo, pr_ref.number
    );

    let pr_json = transport.get_json(&pr_path)?;
    let issue_comments_json = transport.get_json(&issue_comments_path)?;
    let review_comments_json = transport.get_json(&review_comments_path)?;

    let title = pr_json
        .get("title")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let description = pr_json
        .get("body")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let author = pr_json
        .get("user")
        .and_then(|user| user.get("login"))
        .and_then(serde_json::Value::as_str)
        .filter(|login| !login.trim().is_empty())
        .unwrap_or("unknown")
        .to_owned();
    let url = pr_json
        .get("html_url")
        .and_then(serde_json::Value::as_str)
        .filter(|url| {
            url.starts_with("https://github.com/")
                && url.len() <= 2048
                && !url.chars().any(char::is_control)
        })
        .map_or_else(|| pr_ref.html_url(), str::to_owned);
    let base_ref = pr_json
        .get("base")
        .and_then(|base| base.get("ref"))
        .and_then(serde_json::Value::as_str)
        .context("GitHub pull request response is missing base.ref")?
        .to_owned();
    let base_sha = pr_json
        .get("base")
        .and_then(|base| base.get("sha"))
        .and_then(serde_json::Value::as_str)
        .context("GitHub pull request response is missing base.sha")?
        .to_ascii_lowercase();
    let head_sha = pr_json
        .get("head")
        .and_then(|head| head.get("sha"))
        .and_then(serde_json::Value::as_str)
        .context("GitHub pull request response is missing head.sha")?
        .to_ascii_lowercase();

    let mut comments = Vec::new();
    collect_comments(
        &issue_comments_json,
        PrCommentKind::Issue,
        &author,
        &mut comments,
    )
    .context("Parse GitHub pull request issue comments")?;
    collect_comments(
        &review_comments_json,
        PrCommentKind::Review,
        &author,
        &mut comments,
    )
    .context("Parse GitHub pull request review comments")?;

    let metadata = PrBundleMetadata {
        schema: 1,
        repository: pr_ref.repository(),
        number: pr_ref.number,
        url,
        title,
        description,
        author,
        base_ref,
        base_sha,
        head_sha,
        fetched_unix_ms: seeddesk_core::clock::wall_unix_millis(),
        comments,
    };
    metadata.validate()?;
    Ok(metadata)
}

fn collect_comments(
    value: &serde_json::Value,
    kind: PrCommentKind,
    pr_author: &str,
    out: &mut Vec<PrBundleComment>,
) -> Result<()> {
    let entries = value
        .as_array()
        .context("Expected a JSON array of GitHub comments")?;
    for entry in entries {
        let author = entry
            .get("user")
            .and_then(|user| user.get("login"))
            .and_then(serde_json::Value::as_str)
            .filter(|login| !login.trim().is_empty())
            .unwrap_or("unknown")
            .to_owned();
        let is_pr_author = author != "unknown" && author.eq_ignore_ascii_case(pr_author);
        let body = entry
            .get("body")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let (path, line) = match kind {
            PrCommentKind::Issue => (None, None),
            PrCommentKind::Review => (
                entry
                    .get("path")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
                entry
                    .get("line")
                    .and_then(serde_json::Value::as_u64)
                    .or_else(|| {
                        entry
                            .get("original_line")
                            .and_then(serde_json::Value::as_u64)
                    }),
            ),
        };
        out.push(PrBundleComment {
            author,
            is_pr_author,
            kind,
            path,
            line,
            body,
        });
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub enum GitFetchSource {
    RemoteHttps(String),
    #[cfg(test)]
    LocalRepository(PathBuf),
}

impl GitFetchSource {
    fn allow_file_protocol(&self) -> bool {
        match self {
            Self::RemoteHttps(_) => false,
            #[cfg(test)]
            Self::LocalRepository(_) => true,
        }
    }

    fn remote_argument(&self) -> Result<String> {
        match self {
            Self::RemoteHttps(url) => {
                ensure!(
                    url.starts_with("https://github.com/")
                        && !url.chars().any(|c| c.is_control() || c.is_whitespace()),
                    "Git fetch source must be a valid https://github.com repository URL."
                );
                Ok(url.clone())
            }
            #[cfg(test)]
            Self::LocalRepository(path) => {
                ensure!(
                    path.is_absolute(),
                    "Local test Git repository path must be absolute."
                );
                Ok(path
                    .to_str()
                    .context("Local test Git repository path is not UTF-8")?
                    .to_owned())
            }
        }
    }
}

pub fn ingest_github_pr(
    pr_reference: &str,
    canonical_root: &Path,
    storage_root: &Path,
) -> Result<IngestedPrBundle> {
    let origin_remote = read_origin_remote_url(canonical_root)?;
    let pr_ref = parse_pr_reference(pr_reference, origin_remote.as_deref())?;
    let transport = CurlGitHubApiTransport::github_com();
    let git_source = GitFetchSource::RemoteHttps(pr_ref.git_https_url());
    ingest_github_pr_with_sources(
        &pr_ref,
        Some(canonical_root),
        storage_root,
        &transport,
        &git_source,
    )
}

pub fn ingest_github_pr_with_sources(
    pr_ref: &PullRequestRef,
    canonical_root: Option<&Path>,
    storage_root: &Path,
    transport: &dyn GitHubApiTransport,
    git_source: &GitFetchSource,
) -> Result<IngestedPrBundle> {
    require_quarantine_storage_root(storage_root)?;
    let metadata = fetch_pr_metadata(pr_ref, transport)?;

    let bundle_id = uuid::Uuid::new_v4().simple().to_string();
    crate::validate_chat_identity(&bundle_id).context("Generated invalid bundle identity")?;

    let staging_root = ensure_private_subdirectory(storage_root, "staging")?;
    let staging_dir = staging_root.join(&bundle_id);
    DirBuilder::new()
        .mode(0o700)
        .create(&staging_dir)
        .with_context(|| format!("Create bundle staging directory {}", staging_dir.display()))?;
    let _staging_cleanup = StagingDirCleanup(staging_dir.clone());

    let fetch_git_dir = staging_dir.join("fetch.git");
    let staged_bundle_dir = staging_dir.join("bundle");
    DirBuilder::new()
        .mode(0o700)
        .create(&staged_bundle_dir)
        .context("Create staged quarantine bundle directory")?;

    let alternate_objects =
        canonical_root.and_then(|root| resolve_read_only_git_objects(root).ok().flatten());

    init_isolated_bare_repo(&fetch_git_dir, git_source.allow_file_protocol())?;
    fetch_pr_commits(
        &fetch_git_dir,
        alternate_objects.as_deref(),
        pr_ref,
        &metadata,
        git_source,
    )?;

    let diff_bytes = generate_unified_diff(
        &fetch_git_dir,
        alternate_objects.as_deref(),
        &metadata.base_sha,
        &metadata.head_sha,
        git_source.allow_file_protocol(),
    )?;

    let base_tree_dir = staged_bundle_dir.join(BUNDLE_BASE_TREE_DIR);
    let pr_tree_dir = staged_bundle_dir.join(BUNDLE_PR_TREE_DIR);
    extract_commit_tree(
        &fetch_git_dir,
        alternate_objects.as_deref(),
        &metadata.base_sha,
        &base_tree_dir,
        git_source.allow_file_protocol(),
    )
    .context("Extract base commit tree")?;
    extract_commit_tree(
        &fetch_git_dir,
        alternate_objects.as_deref(),
        &metadata.head_sha,
        &pr_tree_dir,
        git_source.allow_file_protocol(),
    )
    .context("Extract pull request commit tree")?;

    let diff_text = String::from_utf8_lossy(&diff_bytes);
    let scan_metadata = metadata.to_scan_metadata();
    let fact_sheet = analyze_pr_bundle(&base_tree_dir, &pr_tree_dir, &diff_text, &scan_metadata)
        .context("Analyze ingested pull request bundle")?;

    let manifest = BundleManifest {
        schema: 1,
        bundle_id: bundle_id.clone(),
        source: metadata.to_quarantine_source(),
        created_unix_ms: seeddesk_core::clock::wall_unix_millis(),
        has_precheck: false,
    };
    manifest.validate()?;

    write_private_json_atomic(
        &staged_bundle_dir.join(BUNDLE_MANIFEST_FILE),
        &manifest,
        "bundle manifest",
    )?;
    write_private_json_atomic(
        &staged_bundle_dir.join(BUNDLE_METADATA_FILE),
        &metadata,
        "pull request metadata",
    )?;
    write_private_bytes_atomic(
        &staged_bundle_dir.join(BUNDLE_DIFF_FILE),
        &diff_bytes,
        "pull request diff",
    )?;
    write_private_json_atomic(
        &staged_bundle_dir.join(BUNDLE_FACT_SHEET_FILE),
        &fact_sheet,
        "pull request fact sheet",
    )?;

    let bundles_root = ensure_private_subdirectory(storage_root, "bundles")?;
    let final_bundle_dir = bundles_root.join(&bundle_id);
    ensure!(
        fs::symlink_metadata(&final_bundle_dir).is_err(),
        "Quarantine bundle directory already exists for {bundle_id}."
    );
    fs::rename(&staged_bundle_dir, &final_bundle_dir).with_context(|| {
        format!(
            "Publish quarantine bundle atomically to {}",
            final_bundle_dir.display()
        )
    })?;
    crate::restrict_directory_durably(&final_bundle_dir, 0o700, "published quarantine bundle")?;
    crate::sync_directory(&bundles_root, "quarantine bundles directory")?;

    let verified_dir = quarantine_bundle_directory(storage_root, &bundle_id)?;
    ensure!(
        verified_dir == final_bundle_dir,
        "Published bundle directory did not match quarantine bundle location."
    );

    Ok(IngestedPrBundle {
        bundle_id,
        bundle_dir: verified_dir,
        manifest,
        metadata,
        fact_sheet,
    })
}

/// Load a published Quarantine pull-request bundle using strict bounded
/// `O_NOFOLLOW` JSON reads.
pub fn load_pr_bundle(bundle_dir: &Path) -> Result<LoadedPrBundle> {
    require_quarantine_storage_root(bundle_dir)?;
    let manifest: BundleManifest = read_bounded_owned_json(
        &bundle_dir.join(BUNDLE_MANIFEST_FILE),
        MAX_MANIFEST_FILE_BYTES,
        "bundle manifest",
    )?;
    manifest.validate()?;
    let metadata: PrBundleMetadata = read_bounded_owned_json(
        &bundle_dir.join(BUNDLE_METADATA_FILE),
        MAX_METADATA_FILE_BYTES,
        "pull request metadata",
    )?;
    metadata.validate()?;
    let fact_sheet: PrFactSheet = read_bounded_owned_json(
        &bundle_dir.join(BUNDLE_FACT_SHEET_FILE),
        MAX_FACT_SHEET_FILE_BYTES,
        "pull request fact sheet",
    )?;
    crate::require_owned_real_directory(
        &bundle_dir.join(BUNDLE_BASE_TREE_DIR),
        "bundle base_tree directory",
    )?;
    crate::require_owned_real_directory(
        &bundle_dir.join(BUNDLE_PR_TREE_DIR),
        "bundle pr_tree directory",
    )?;
    Ok(LoadedPrBundle {
        bundle_dir: bundle_dir.to_path_buf(),
        manifest,
        metadata,
        fact_sheet,
    })
}

pub fn read_bounded_owned_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    limit: u64,
    label: &str,
) -> Result<T> {
    let bytes = read_bounded_owned_bytes(path, limit, label)?;
    serde_json::from_slice(&bytes).with_context(|| format!("Parse {label} from {}", path.display()))
}

pub fn read_bounded_owned_bytes(path: &Path, limit: u64, label: &str) -> Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("Open {label} at {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("Inspect {label} at {}", path.display()))?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.len() <= limit,
        "{label} must be an owned regular file within its size limit."
    );
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .with_context(|| format!("Read {label} from {}", path.display()))?;
    ensure!(
        bytes.len() as u64 <= limit,
        "{label} exceeded its maximum size of {limit} bytes."
    );
    Ok(bytes)
}

pub fn write_private_bytes_atomic(path: &Path, bytes: &[u8], label: &str) -> Result<()> {
    let mut replacing = seeddesk_atomic_file::Replacing::create_exact(path)
        .with_context(|| format!("Stage {label} at {}", path.display()))?;
    replacing
        .write_all(bytes)
        .with_context(|| format!("Write {label} at {}", path.display()))?;
    replacing
        .commit_synced_with_permissions(fs::Permissions::from_mode(0o600))
        .with_context(|| format!("Publish {label} at {}", path.display()))
}

pub fn write_private_json_atomic<T: Serialize>(path: &Path, value: &T, label: &str) -> Result<()> {
    let bytes =
        serde_json::to_vec_pretty(value).with_context(|| format!("Serialize {label} as JSON"))?;
    write_private_bytes_atomic(path, &bytes, label)
}

pub(super) fn require_quarantine_storage_root(path: &Path) -> Result<()> {
    ensure!(
        !path.components().any(|component| {
            matches!(component, Component::ParentDir)
                || component.as_os_str()
                    == seeddesk_workflow::worktree_storage::MUTATOR_WORKTREE_STORAGE_ROOT_NAME
        }),
        "Quarantine storage must stay outside Mutator worktrees and contain no parent traversal."
    );
    let normalized: PathBuf = path.components().collect();
    for ancestor in normalized
        .ancestors()
        .filter(|ancestor| !ancestor.as_os_str().is_empty())
    {
        crate::require_real_directory(ancestor, "quarantine storage ancestor")?;
    }
    crate::require_owned_real_directory(&normalized, "quarantine storage directory")
}

pub(super) fn ensure_private_subdirectory(parent: &Path, name: &str) -> Result<PathBuf> {
    require_quarantine_storage_root(parent)?;
    let path = parent.join(name);
    match DirBuilder::new().mode(0o700).create(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Create quarantine subdirectory {}", path.display()))
        }
    }
    let verified = crate::create_or_verify_real_subdirectory(
        parent,
        Path::new(name),
        "quarantine storage directory",
    )?;
    require_quarantine_storage_root(&verified)?;
    crate::restrict_directory_durably(&verified, 0o700, "quarantine storage directory")?;
    Ok(verified)
}

pub(super) struct StagingDirCleanup(pub(super) PathBuf);

impl Drop for StagingDirCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn configure_safe_git_env(command: &mut Command, alternate_objects: Option<&Path>) {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_CONFIG_SYSTEM")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_SSH_COMMAND");
    if let Some(objects) = alternate_objects {
        command.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects);
    }
}

pub(super) fn safe_git_command(
    git_dir: &Path,
    alternate_objects: Option<&Path>,
    allow_file_protocol: bool,
) -> Command {
    let mut command = Command::new("/usr/bin/git");
    configure_safe_git_env(&mut command, alternate_objects);
    let protocol_rule = if allow_file_protocol {
        "protocol.file.allow=always"
    } else {
        "protocol.file.allow=never"
    };
    command.arg("--git-dir").arg(git_dir).args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.symlinks=false",
        "-c",
        "core.autocrlf=false",
        "-c",
        "diff.external=",
        "-c",
        "diff.mnemonicPrefix=false",
        "-c",
        "diff.noprefix=false",
        "-c",
        "core.pager=cat",
        "-c",
        "gc.auto=0",
        "-c",
        "maintenance.auto=false",
        "-c",
        "submodule.recurse=false",
        "-c",
        protocol_rule,
    ]);
    command
}

/// Resolve canonical's read-only Git object store for alternate lookups without
/// ever writing to canonical's `.git` directory.
fn resolve_read_only_git_objects(canonical_root: &Path) -> Result<Option<PathBuf>> {
    let Ok((_, common_dir)) = crate::resolve_canonical_repository(canonical_root) else {
        return Ok(None);
    };
    let objects_dir = common_dir.join("objects");
    if fs::symlink_metadata(&objects_dir).is_ok_and(|metadata| metadata.is_dir()) {
        Ok(Some(objects_dir))
    } else {
        Ok(None)
    }
}

fn init_isolated_bare_repo(fetch_git_dir: &Path, allow_file_protocol: bool) -> Result<()> {
    let mut command = Command::new("/usr/bin/git");
    configure_safe_git_env(&mut command, None);
    let protocol_rule = if allow_file_protocol {
        "protocol.file.allow=always"
    } else {
        "protocol.file.allow=never"
    };
    command
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "-c",
            protocol_rule,
            "init",
            "--bare",
            "--quiet",
        ])
        .arg(fetch_git_dir);
    let outcome = run_bounded_host_command(
        &mut command,
        None,
        MAX_GIT_STDERR_BYTES,
        MAX_GIT_STDERR_BYTES,
        GIT_INGEST_WATCHDOG,
        GIT_LOCAL_TIMEOUT,
    )
    .context("Initialize temporary bare repository for PR fetch")?;
    ensure!(
        outcome.status.success(),
        "Could not initialize isolated PR fetch repository: {}",
        String::from_utf8_lossy(&outcome.stderr).trim()
    );
    Ok(())
}

pub(super) fn commit_exists_in_repo(
    fetch_git_dir: &Path,
    alternate_objects: Option<&Path>,
    sha: &str,
    allow_file_protocol: bool,
) -> Result<bool> {
    let mut command = safe_git_command(fetch_git_dir, alternate_objects, allow_file_protocol);
    command.args(["cat-file", "-e", &format!("{sha}^{{commit}}")]);
    let outcome = run_bounded_host_command(
        &mut command,
        None,
        4096,
        MAX_GIT_STDERR_BYTES,
        GIT_INGEST_WATCHDOG,
        GIT_LOCAL_TIMEOUT,
    )?;
    Ok(outcome.status.success())
}

fn fetch_pr_commits(
    fetch_git_dir: &Path,
    alternate_objects: Option<&Path>,
    pr_ref: &PullRequestRef,
    metadata: &PrBundleMetadata,
    git_source: &GitFetchSource,
) -> Result<()> {
    let remote = git_source.remote_argument()?;
    let allow_file = git_source.allow_file_protocol();

    let head_refspec = format!("+refs/pull/{}/head:refs/quarantine/pr-head", pr_ref.number);
    let mut fetch_head = safe_git_command(fetch_git_dir, alternate_objects, allow_file);
    fetch_head
        .args(["fetch", "--no-tags", "--no-recurse-submodules", "--"])
        .arg(&remote)
        .arg(&head_refspec);
    let outcome = run_bounded_host_command(
        &mut fetch_head,
        None,
        MAX_GIT_STDERR_BYTES,
        MAX_GIT_STDERR_BYTES,
        GIT_INGEST_WATCHDOG,
        GIT_FETCH_TIMEOUT,
    )
    .context("Fetch pull request head commit into isolated bare repository")?;
    ensure!(
        outcome.status.success(),
        "Could not fetch pull request #{} from GitHub: {}",
        pr_ref.number,
        String::from_utf8_lossy(&outcome.stderr).trim()
    );

    let mut rev_parse = safe_git_command(fetch_git_dir, alternate_objects, allow_file);
    rev_parse.args(["rev-parse", "--verify", "refs/quarantine/pr-head^{commit}"]);
    let parsed = run_bounded_host_command(
        &mut rev_parse,
        None,
        128,
        MAX_GIT_STDERR_BYTES,
        GIT_INGEST_WATCHDOG,
        GIT_LOCAL_TIMEOUT,
    )
    .context("Resolve fetched pull request head commit")?;
    ensure!(
        parsed.status.success(),
        "Fetched pull request ref did not resolve to a Git commit."
    );
    let fetched_head = String::from_utf8(parsed.stdout)
        .context("Fetched commit SHA is not valid UTF-8")?
        .trim()
        .to_ascii_lowercase();
    ensure!(
        fetched_head == metadata.head_sha,
        "Pull request head commit changed while fetching (expected {}, fetched {}). Retry ingestion.",
        metadata.head_sha,
        fetched_head
    );

    if !commit_exists_in_repo(
        fetch_git_dir,
        alternate_objects,
        &metadata.base_sha,
        allow_file,
    )? {
        let mut fetch_base_sha = safe_git_command(fetch_git_dir, alternate_objects, allow_file);
        fetch_base_sha
            .args(["fetch", "--no-tags", "--no-recurse-submodules", "--"])
            .arg(&remote)
            .arg(&metadata.base_sha);
        let _ = run_bounded_host_command(
            &mut fetch_base_sha,
            None,
            MAX_GIT_STDERR_BYTES,
            MAX_GIT_STDERR_BYTES,
            GIT_INGEST_WATCHDOG,
            GIT_FETCH_TIMEOUT,
        );
    }

    if !commit_exists_in_repo(
        fetch_git_dir,
        alternate_objects,
        &metadata.base_sha,
        allow_file,
    )? && is_safe_branch_ref(&metadata.base_ref)
    {
        let base_refspec = format!("+refs/heads/{}:refs/quarantine/pr-base", metadata.base_ref);
        let mut fetch_base_ref = safe_git_command(fetch_git_dir, alternate_objects, allow_file);
        fetch_base_ref
            .args(["fetch", "--no-tags", "--no-recurse-submodules", "--"])
            .arg(&remote)
            .arg(&base_refspec);
        let _ = run_bounded_host_command(
            &mut fetch_base_ref,
            None,
            MAX_GIT_STDERR_BYTES,
            MAX_GIT_STDERR_BYTES,
            GIT_INGEST_WATCHDOG,
            GIT_FETCH_TIMEOUT,
        );
    }

    ensure!(
        commit_exists_in_repo(
            fetch_git_dir,
            alternate_objects,
            &metadata.base_sha,
            allow_file
        )?,
        "Could not obtain base commit {} for pull request #{}.",
        metadata.base_sha,
        pr_ref.number
    );
    Ok(())
}

fn is_safe_branch_ref(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 256
        && !branch.starts_with('-')
        && !branch.starts_with('/')
        && !branch.ends_with('/')
        && !branch.contains("..")
        && !branch.contains(':')
        && !branch.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub(super) fn generate_unified_diff(
    fetch_git_dir: &Path,
    alternate_objects: Option<&Path>,
    base_sha: &str,
    head_sha: &str,
    allow_file_protocol: bool,
) -> Result<Vec<u8>> {
    let mut command = safe_git_command(fetch_git_dir, alternate_objects, allow_file_protocol);
    command.args([
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--binary",
        "--no-color",
        base_sha,
        head_sha,
    ]);
    let outcome = run_bounded_host_command(
        &mut command,
        None,
        MAX_DIFF_BYTES,
        MAX_GIT_STDERR_BYTES,
        GIT_INGEST_WATCHDOG,
        GIT_LOCAL_TIMEOUT,
    )
    .context("Generate unified pull request diff")?;
    ensure!(
        outcome.status.success(),
        "Could not generate pull request diff: {}",
        String::from_utf8_lossy(&outcome.stderr).trim()
    );
    Ok(outcome.stdout)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TreeEntryKind {
    Regular { executable: bool },
    Symlink,
}

#[derive(Clone, Debug)]
struct TreeEntry {
    kind: TreeEntryKind,
    oid: String,
    relative_path: String,
}

/// Extract a Git commit tree without invoking hooks, `.gitattributes`, or
/// copying any `.git` directory.
pub(super) fn extract_commit_tree(
    fetch_git_dir: &Path,
    alternate_objects: Option<&Path>,
    commit_sha: &str,
    dest_root: &Path,
    allow_file_protocol: bool,
) -> Result<()> {
    DirBuilder::new()
        .mode(0o700)
        .create(dest_root)
        .with_context(|| format!("Create extraction directory {}", dest_root.display()))?;

    let mut ls_tree = safe_git_command(fetch_git_dir, alternate_objects, allow_file_protocol);
    ls_tree.args(["ls-tree", "-r", "-z", commit_sha]);
    let listing = run_bounded_host_command(
        &mut ls_tree,
        None,
        MAX_GIT_OUTPUT_BYTES,
        MAX_GIT_STDERR_BYTES,
        GIT_INGEST_WATCHDOG,
        GIT_LOCAL_TIMEOUT,
    )
    .context("List files in Git commit tree")?;
    ensure!(
        listing.status.success(),
        "Could not inspect Git tree for {commit_sha}: {}",
        String::from_utf8_lossy(&listing.stderr).trim()
    );

    let entries = parse_ls_tree_entries(&listing.stdout)?;
    if entries.is_empty() {
        return Ok(());
    }

    let mut cat_file = safe_git_command(fetch_git_dir, alternate_objects, allow_file_protocol);
    cat_file
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);

    let mut guard = ProcessGroupGuard(Some(
        cat_file
            .spawn()
            .context("Start git cat-file --batch for clean tree extraction")?,
    ));
    let child = guard.0.as_mut().expect("cat-file child spawned");
    let mut stdin = child.stdin.take().expect("cat-file stdin piped");
    let stdout = child.stdout.take().expect("cat-file stdout piped");
    let mut stderr = child.stderr.take().expect("cat-file stderr piped");

    let entries_ref = &entries;
    let extract_result = std::thread::scope(|scope| -> Result<()> {
        let writer = scope.spawn(move || -> io::Result<()> {
            for entry in entries_ref {
                writeln!(stdin, "{}", entry.oid)?;
            }
            stdin.flush()?;
            drop(stdin);
            Ok(())
        });

        let mut reader = BufReader::new(stdout);
        let mut total_bytes: u64 = 0;
        let mut header = String::new();
        for entry in entries_ref {
            header.clear();
            let read = reader
                .read_line(&mut header)
                .context("Read git cat-file object header")?;
            ensure!(read > 0, "git cat-file ended before extracting all files.");
            let line = header.trim_end_matches('\n');
            let parts: Vec<&str> = line.split(' ').collect();
            ensure!(
                parts.len() == 3 && parts[0] == entry.oid && parts[1] == "blob",
                "Unexpected git cat-file header for {}: {line}",
                entry.relative_path
            );
            let size: u64 = parts[2]
                .parse()
                .with_context(|| format!("Invalid blob size in git cat-file header: {line}"))?;
            ensure!(
                size <= MAX_SINGLE_FILE_BYTES,
                "File {} exceeds the maximum single-file extraction limit ({MAX_SINGLE_FILE_BYTES} bytes).",
                entry.relative_path
            );
            total_bytes = total_bytes
                .checked_add(size)
                .filter(|total| *total <= MAX_TREE_BYTES)
                .context("Extracted pull request tree exceeds the maximum size limit.")?;

            let dest_path = prepare_safe_extraction_path(dest_root, &entry.relative_path)?;
            match entry.kind {
                TreeEntryKind::Regular { executable } => {
                    let mode = if executable { 0o755 } else { 0o644 };
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(mode)
                        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                        .open(&dest_path)
                        .with_context(|| {
                            format!("Create extracted file {}", entry.relative_path)
                        })?;
                    let copied = io::copy(&mut reader.by_ref().take(size), &mut file)
                        .with_context(|| format!("Write extracted file {}", entry.relative_path))?;
                    ensure!(
                        copied == size,
                        "Truncated Git blob stream while extracting {}.",
                        entry.relative_path
                    );
                    file.set_permissions(fs::Permissions::from_mode(mode))
                        .with_context(|| {
                            format!("Set permissions on extracted file {}", entry.relative_path)
                        })?;
                }
                TreeEntryKind::Symlink => {
                    ensure!(
                        size > 0 && size <= MAX_SYMLINK_TARGET_BYTES,
                        "Symbolic link {} has an invalid target length ({size} bytes).",
                        entry.relative_path
                    );
                    let mut target = vec![0_u8; size as usize];
                    reader.read_exact(&mut target).with_context(|| {
                        format!("Read symlink target for {}", entry.relative_path)
                    })?;
                    ensure!(
                        !target.contains(&0),
                        "Symbolic link {} contains a NUL byte in its target.",
                        entry.relative_path
                    );
                    std::os::unix::fs::symlink(OsStr::from_bytes(&target), &dest_path)
                        .with_context(|| {
                            format!("Create extracted symlink {}", entry.relative_path)
                        })?;
                }
            }

            let mut trailing = [0_u8; 1];
            reader
                .read_exact(&mut trailing)
                .context("Read git cat-file record delimiter")?;
            ensure!(
                trailing[0] == b'\n',
                "Malformed git cat-file stream delimiter after {}.",
                entry.relative_path
            );
        }

        // Wait for the stdin feeder to finish; ignore BrokenPipe if extraction aborted early.
        match writer.join() {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            Ok(Err(error)) => Err(error).context("Write object IDs to git cat-file"),
            Err(_) => bail!("git cat-file input thread panicked"),
        }
    });

    if let Err(error) = extract_result {
        drop(guard);
        return Err(error);
    }

    let mut stderr_bytes = Vec::new();
    let _ = stderr
        .by_ref()
        .take(MAX_GIT_STDERR_BYTES as u64)
        .read_to_end(&mut stderr_bytes);
    let bound = GIT_INGEST_WATCHDOG.within(GIT_LOCAL_TIMEOUT);
    let status = seeddesk_wait::child_exit(guard.0.as_mut().expect("cat-file still owned"), &bound)
        .context("Wait for git cat-file to finish")?;
    let Some(status) = status else {
        drop(guard);
        bail!("git cat-file timed out while extracting pull request files.");
    };
    guard.0 = None;
    ensure!(
        status.success(),
        "git cat-file failed while extracting pull request files: {}",
        String::from_utf8_lossy(&stderr_bytes).trim()
    );
    Ok(())
}

fn parse_ls_tree_entries(raw: &[u8]) -> Result<Vec<TreeEntry>> {
    let mut entries = Vec::new();
    for record in raw.split(|&byte| byte == 0) {
        if record.is_empty() {
            continue;
        }
        ensure!(
            entries.len() < MAX_TREE_FILES,
            "Pull request tree exceeds the maximum of {MAX_TREE_FILES} files."
        );
        let Some(tab) = record.iter().position(|&byte| byte == b'\t') else {
            bail!("Malformed git ls-tree record without tab separator.");
        };
        let meta = std::str::from_utf8(&record[..tab])
            .context("git ls-tree metadata is not valid UTF-8")?;
        let path = std::str::from_utf8(&record[tab + 1..])
            .context("Pull request file path is not valid UTF-8")?;
        validate_extracted_relative_path(path)?;

        let parts: Vec<&str> = meta.split(' ').collect();
        ensure!(parts.len() == 3, "Malformed git ls-tree metadata: {meta}");
        let (mode, kind_str, oid) = (parts[0], parts[1], parts[2]);
        validate_git_sha(oid, "Git tree object ID")?;

        let kind = match (mode, kind_str) {
            ("100644", "blob") => TreeEntryKind::Regular { executable: false },
            ("100755", "blob") => TreeEntryKind::Regular { executable: true },
            ("120000", "blob") => TreeEntryKind::Symlink,
            ("160000", "commit") => {
                bail!("Pull request contains an unsupported Git submodule entry at {path}.");
            }
            _ => {
                bail!("Pull request contains an unsupported Git entry mode {mode} ({kind_str}) at {path}.");
            }
        };
        entries.push(TreeEntry {
            kind,
            oid: oid.to_ascii_lowercase(),
            relative_path: path.to_owned(),
        });
    }
    Ok(entries)
}

fn validate_extracted_relative_path(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty() && !path.starts_with('/') && !path.ends_with('/') && !path.contains('\0'),
        "Refused invalid pull request path: {path:?}"
    );
    for component in path.split('/') {
        ensure!(
            !component.is_empty() && component != "." && component != "..",
            "Refused unsafe path component in pull request path: {path}"
        );
        ensure!(
            !component.eq_ignore_ascii_case(".git"),
            "Refused prohibited .git entry inside pull request tree: {path}"
        );
    }
    Ok(())
}

/// Create missing parent directories below `dest_root` while verifying that no
/// intermediate component is a symbolic link.
fn prepare_safe_extraction_path(dest_root: &Path, relative_path: &str) -> Result<PathBuf> {
    let mut current = dest_root.to_path_buf();
    let components: Vec<&str> = relative_path.split('/').collect();
    for component in &components[..components.len().saturating_sub(1)] {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                ensure!(
                    !metadata.file_type().is_symlink() && metadata.is_dir(),
                    "Extraction path {} collides with a non-directory or symbolic link.",
                    current.display()
                );
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                DirBuilder::new()
                    .mode(0o700)
                    .create(&current)
                    .with_context(|| {
                        format!("Create extraction parent directory {}", current.display())
                    })?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("Inspect extraction parent directory {}", current.display())
                });
            }
        }
    }
    current.push(components[components.len() - 1]);
    ensure!(
        fs::symlink_metadata(&current).is_err(),
        "Duplicate entry encountered while extracting {relative_path}."
    );
    Ok(current)
}

pub(super) struct HostCommandOutput {
    pub(super) status: ExitStatus,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

struct ProcessGroupGuard(Option<Child>);

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            if let Ok(pid) = i32::try_from(child.id()) {
                if pid > 0 {
                    // SAFETY: `-pid` addresses only this child's dedicated process group
                    // created via `process_group(0)` before the child is reaped.
                    let _ = unsafe { libc::kill(-pid, libc::SIGKILL) };
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn set_nonblocking(fd: &OwnedFd) -> io::Result<()> {
    // SAFETY: `fd` is a valid open pipe descriptor owned by this process.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn read_nonblocking_fd(fd: &OwnedFd, buffer: &mut [u8]) -> io::Result<usize> {
    // SAFETY: `fd` is valid and `buffer` is a valid writable slice.
    let count = unsafe {
        libc::read(
            fd.as_raw_fd(),
            buffer.as_mut_ptr().cast::<libc::c_void>(),
            buffer.len(),
        )
    };
    if count < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(count as usize)
    }
}

/// Run a host command in its own process group with bounded stdout/stderr,
/// optional small stdin payload, and a hard wall-clock deadline.
pub(super) fn run_bounded_host_command(
    command: &mut Command,
    stdin_payload: Option<&[u8]>,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
    watchdog: Watchdog,
    timeout: Duration,
) -> Result<HostCommandOutput> {
    command
        .stdin(if stdin_payload.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);

    let mut guard = ProcessGroupGuard(Some(command.spawn().context("Start host helper command")?));
    let child = guard.0.as_mut().expect("child spawned");

    if let Some(payload) = stdin_payload {
        let mut stdin = child.stdin.take().expect("stdin piped");
        if let Err(error) = stdin.write_all(payload) {
            if error.kind() != io::ErrorKind::BrokenPipe {
                return Err(error).context("Write stdin payload to host helper command");
            }
        }
        drop(stdin);
    }

    let mut stdout_fd = Some(OwnedFd::from(child.stdout.take().expect("stdout piped")));
    let mut stderr_fd = Some(OwnedFd::from(child.stderr.take().expect("stderr piped")));
    if let Some(fd) = &stdout_fd {
        set_nonblocking(fd)?;
    }
    if let Some(fd) = &stderr_fd {
        set_nonblocking(fd)?;
    }

    let bound = watchdog.within(timeout);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut chunk = [0_u8; 8192];

    while stdout_fd.is_some() || stderr_fd.is_some() {
        let mut polled = Vec::with_capacity(2);
        let mut is_stdout = Vec::with_capacity(2);
        if let Some(fd) = &stdout_fd {
            polled.push((fd.as_fd(), Interest::Readable));
            is_stdout.push(true);
        }
        if let Some(fd) = &stderr_fd {
            polled.push((fd.as_fd(), Interest::Readable));
            is_stdout.push(false);
        }

        let Some(ready_index) = seeddesk_wait::first_ready(&polled, &bound)? else {
            drop(guard);
            bail!(
                "Host command timed out after {} seconds.",
                timeout.as_secs().max(1)
            );
        };

        let reading_stdout = is_stdout[ready_index];
        let target_fd = if reading_stdout {
            stdout_fd.as_ref().expect("stdout open")
        } else {
            stderr_fd.as_ref().expect("stderr open")
        };

        loop {
            match read_nonblocking_fd(target_fd, &mut chunk) {
                Ok(0) => {
                    if reading_stdout {
                        stdout_fd = None;
                    } else {
                        stderr_fd = None;
                    }
                    break;
                }
                Ok(count) => {
                    if reading_stdout {
                        if stdout.len().saturating_add(count) > max_stdout_bytes {
                            drop(guard);
                            bail!(
                                "Command output exceeded the maximum limit of {max_stdout_bytes} bytes."
                            );
                        }
                        stdout.extend_from_slice(&chunk[..count]);
                    } else {
                        let remaining = max_stderr_bytes.saturating_sub(stderr.len());
                        if remaining > 0 {
                            let take = count.min(remaining);
                            stderr.extend_from_slice(&chunk[..take]);
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error).context("Read host command pipe"),
            }
        }
    }

    let child = guard.0.as_mut().expect("child still running");
    let Some(status) = seeddesk_wait::child_exit(child, &bound)? else {
        drop(guard);
        bail!(
            "Host command timed out after {} seconds.",
            timeout.as_secs().max(1)
        );
    };
    guard.0 = None;
    Ok(HostCommandOutput {
        status,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quarantine::fact_sheet::{AnomalyKind, OverallRiskTier, TrustZone};
    use crate::store::quarantine_storage_directory;
    use std::{
        collections::BTreeMap,
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::{Arc, Mutex},
        thread,
    };

    #[test]
    fn parses_valid_pr_references_and_rejects_malformed_inputs() {
        let https_origin = Some("https://github.com/SeedDesk/SeedDesk.git");
        let ssh_origin = Some("git@github.com:SeedDesk/SeedDesk.git");

        for input in [
            "https://github.com/SeedDesk/SeedDesk/pull/42",
            "https://github.com/SeedDesk/SeedDesk/pull/42/",
            "https://github.com/SeedDesk/SeedDesk/pull/42/files",
            "https://github.com/SeedDesk/SeedDesk/pull/42/commits",
            "https://github.com/SeedDesk/SeedDesk/pull/42/checks",
            "https://github.com/SeedDesk/SeedDesk/pull/42/files/",
            "SeedDesk/SeedDesk#42",
            "  SeedDesk/SeedDesk#42  ",
        ] {
            let parsed = parse_pr_reference(input, None).expect(input);
            assert_eq!(parsed.owner, "SeedDesk");
            assert_eq!(parsed.repo, "SeedDesk");
            assert_eq!(parsed.number, 42);
            assert_eq!(parsed.repository(), "SeedDesk/SeedDesk");
            assert_eq!(
                parsed.html_url(),
                "https://github.com/SeedDesk/SeedDesk/pull/42"
            );
        }

        for origin in [
            https_origin,
            ssh_origin,
            Some("https://github.com/SeedDesk/SeedDesk"),
            Some("git@github.com:SeedDesk/SeedDesk"),
        ] {
            for input in ["#42", "42"] {
                let parsed = parse_pr_reference(input, origin).expect(input);
                assert_eq!(parsed.owner, "SeedDesk");
                assert_eq!(parsed.repo, "SeedDesk");
                assert_eq!(parsed.number, 42);
            }
        }

        let dot_repo = parse_pr_reference("my-org/.github#7", None).unwrap();
        assert_eq!(dot_repo.owner, "my-org");
        assert_eq!(dot_repo.repo, ".github");
        assert_eq!(dot_repo.number, 7);

        for invalid in [
            "",
            "   ",
            "0",
            "#0",
            "+42",
            "-1",
            "owner/repo#0",
            "https://github.com/owner/repo/pull/0",
            "http://github.com/owner/repo/pull/1",
            "https://evil.example/owner/repo/pull/1",
            "https://github.com.evil.example/owner/repo/pull/1",
            "https://user@github.com/owner/repo/pull/1",
            "https://github.com/owner/repo/issues/1",
            "https://github.com/owner/repo/pull/1/extra",
            "https://github.com/owner/repo/pull/1?w=1",
            "https://github.com/owner/repo/pull/1#discussion",
            "https://github.com/../repo/pull/1",
            "https://github.com/owner/a..b/pull/1",
            "../repo#1",
            "owner/..#1",
            "owner/re..po#1",
            "owner/repo/extra#1",
            "owner/repo#1\n",
            "owner/repo#1\x00",
            "owner/repo#1\x1b",
            "owner/repo#abc",
        ] {
            assert!(
                parse_pr_reference(invalid, https_origin).is_err(),
                "expected invalid reference to be rejected: {invalid:?}"
            );
        }

        assert!(parse_pr_reference("#42", None).is_err());
        assert!(parse_pr_reference("#42", Some("https://gitlab.com/a/b.git")).is_err());
        assert!(parse_pr_reference("#42", Some("git@gitlab.com:a/b.git")).is_err());
        assert!(parse_pr_reference("#42", Some("https://github.com/a/../b.git")).is_err());
    }

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let mut command = Command::new("/usr/bin/git");
        configure_safe_git_env(&mut command, None);
        let output = command
            .args([
                "-c",
                "user.name=Test Author",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
                "-C",
            ])
            .arg(dir)
            .args(args)
            .output()
            .expect("run test git command");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn snapshot_directory_contents(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut map = BTreeMap::new();
        fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let path = entry.path();
                let rel = path.strip_prefix(base).unwrap().to_path_buf();
                let meta = fs::symlink_metadata(&path).unwrap();
                if meta.is_dir() {
                    walk(base, &path, out);
                } else if meta.file_type().is_symlink() {
                    out.insert(
                        rel,
                        fs::read_link(&path)
                            .unwrap()
                            .as_os_str()
                            .as_bytes()
                            .to_vec(),
                    );
                } else {
                    out.insert(rel, fs::read(&path).unwrap());
                }
            }
        }
        walk(root, root, &mut map);
        map
    }

    struct ObservedRequest {
        auth_header: Option<String>,
    }

    struct MockGitHubServer {
        base_url: String,
        observed_requests: Arc<Mutex<Vec<ObservedRequest>>>,
        handle: thread::JoinHandle<()>,
    }

    fn spawn_mock_github_server(routes: BTreeMap<String, (u16, String)>) -> MockGitHubServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback mock server");
        let addr = listener.local_addr().unwrap();
        let expected_requests = routes.len();
        let observed = Arc::new(Mutex::new(Vec::new()));
        let observed_clone = Arc::clone(&observed);

        let handle = thread::spawn(move || {
            for _ in 0..expected_requests {
                let (mut stream, _) = listener.accept().expect("accept curl connection");
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let mut auth_header = None;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line == "\n" || line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("authorization") {
                            auth_header = Some(value.trim().to_owned());
                        }
                    }
                }
                observed_clone
                    .lock()
                    .unwrap()
                    .push(ObservedRequest { auth_header });

                let (status, body) = routes.get(&path).cloned().unwrap_or_else(|| {
                    (404, serde_json::json!({"message": "Not Found"}).to_string())
                });
                let reason = match status {
                    200 => "OK",
                    403 => "Forbidden",
                    404 => "Not Found",
                    _ => "Error",
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(response.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });

        MockGitHubServer {
            base_url: format!("http://{addr}"),
            observed_requests: observed,
            handle,
        }
    }

    #[test]
    fn end_to_end_local_pr_ingestion_produces_clean_bundle_and_leaves_canonical_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let remote_bare = temp.path().join("remote.git");
        let work_repo = temp.path().join("work");
        let canonical = temp.path().join("SeedDesk");
        fs::create_dir(&remote_bare).unwrap();
        fs::create_dir(&work_repo).unwrap();
        fs::create_dir(&canonical).unwrap();

        run_git(&remote_bare, &["init", "--bare", "--quiet"]);
        run_git(&work_repo, &["init", "--quiet"]);
        run_git(&work_repo, &["checkout", "-b", "main"]);
        fs::create_dir_all(work_repo.join("apps/demo/src")).unwrap();
        seeddesk_atomic_file::write(work_repo.join("apps/demo/src/main.rs"), "fn main() {}\n")
            .unwrap();
        seeddesk_atomic_file::write(work_repo.join("README.md"), "# SeedDesk\n").unwrap();
        run_git(&work_repo, &["add", "."]);
        run_git(&work_repo, &["commit", "-m", "Base commit"]);
        let base_sha = run_git(&work_repo, &["rev-parse", "HEAD"]);
        run_git(
            &work_repo,
            &["remote", "add", "origin", remote_bare.to_str().unwrap()],
        );
        run_git(&work_repo, &["push", "origin", "main"]);

        let mut clone_cmd = Command::new("/usr/bin/git");
        configure_safe_git_env(&mut clone_cmd, None);
        assert!(clone_cmd
            .args([
                "-c",
                "protocol.file.allow=always",
                "-c",
                "core.hooksPath=/dev/null",
                "clone",
                "--quiet",
            ])
            .arg(&remote_bare)
            .arg(&canonical)
            .status()
            .unwrap()
            .success());
        let canonical_git_before = snapshot_directory_contents(&canonical.join(".git"));

        run_git(&work_repo, &["checkout", "-b", "pr-7"]);
        fs::create_dir_all(work_repo.join("scripts")).unwrap();
        seeddesk_atomic_file::write(
            work_repo.join("scripts/helper.sh"),
            "#!/bin/sh\nCommand::new\n",
        )
        .unwrap();
        fs::set_permissions(
            work_repo.join("scripts/helper.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        seeddesk_atomic_file::write(
            work_repo.join("apps/demo/src/main.rs"),
            "fn main() { unsafe {} }\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(work_repo.join(".gitattributes"), "* export-ignore\n").unwrap();
        run_git(&work_repo, &["add", "."]);
        run_git(&work_repo, &["commit", "-m", "PR 7 changes"]);
        let head_sha = run_git(&work_repo, &["rev-parse", "HEAD"]);
        run_git(&work_repo, &["push", "origin", "HEAD:refs/pull/7/head"]);

        let pr_body = serde_json::json!({
            "title": "Add demo helper",
            "body": "Improves demo behavior.",
            "html_url": "https://github.com/SeedDesk/SeedDesk/pull/7",
            "user": { "login": "alice" },
            "base": { "ref": "main", "sha": base_sha },
            "head": { "sha": head_sha },
        })
        .to_string();
        let issue_comments = serde_json::json!([
            {
                "user": { "login": "alice" },
                "body": "Author self-note on PR."
            },
            {
                "user": { "login": "mallory" },
                "body": "Looks fine\u{e0041}\u{e0042} to me!"
            }
        ])
        .to_string();
        let review_comments = serde_json::json!([
            {
                "user": { "login": "bob" },
                "path": "scripts/helper.sh",
                "line": 2,
                "body": "Please double-check permissions."
            }
        ])
        .to_string();

        let mut routes = BTreeMap::new();
        routes.insert(
            "/repos/SeedDesk/SeedDesk/pulls/7".to_owned(),
            (200, pr_body),
        );
        routes.insert(
            "/repos/SeedDesk/SeedDesk/issues/7/comments?per_page=100".to_owned(),
            (200, issue_comments),
        );
        routes.insert(
            "/repos/SeedDesk/SeedDesk/pulls/7/comments?per_page=100".to_owned(),
            (200, review_comments),
        );

        // Built from parts so that no literal here reads as a real GitHub
        // sign-in token to a secret scanner.
        let token = ["gh", "o_test_secret_token_987654321"].concat();
        let mock_server = spawn_mock_github_server(routes);
        let transport = CurlGitHubApiTransport::for_test_loopback(
            mock_server.base_url,
            Some(token.clone()),
            MAX_GITHUB_API_RESPONSE_BYTES,
        )
        .unwrap();

        let storage_root = quarantine_storage_directory(&canonical).unwrap();
        let pr_ref = parse_pr_reference("SeedDesk/SeedDesk#7", None).unwrap();
        let ingested = ingest_github_pr_with_sources(
            &pr_ref,
            Some(&canonical),
            &storage_root,
            &transport,
            &GitFetchSource::LocalRepository(remote_bare),
        )
        .unwrap();
        mock_server.handle.join().unwrap();

        let requests = mock_server.observed_requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        for req in requests.iter() {
            assert_eq!(
                req.auth_header.as_deref(),
                Some(format!("Bearer {token}").as_str())
            );
        }

        assert!(ingested.bundle_dir.join(BUNDLE_MANIFEST_FILE).is_file());
        assert!(ingested.bundle_dir.join(BUNDLE_METADATA_FILE).is_file());
        assert!(ingested.bundle_dir.join(BUNDLE_DIFF_FILE).is_file());
        assert!(ingested.bundle_dir.join(BUNDLE_FACT_SHEET_FILE).is_file());
        assert!(ingested.bundle_dir.join(BUNDLE_BASE_TREE_DIR).is_dir());
        assert!(ingested.bundle_dir.join(BUNDLE_PR_TREE_DIR).is_dir());
        assert!(!ingested.bundle_dir.join("base_tree/.git").exists());
        assert!(!ingested.bundle_dir.join("pr_tree/.git").exists());
        assert!(!ingested.bundle_dir.join("fetch.git").exists());
        assert!(!storage_root
            .join("staging")
            .join(&ingested.bundle_id)
            .exists());

        // Export-ignore in .gitattributes must NOT hide files from clean extraction!
        assert!(ingested
            .bundle_dir
            .join("pr_tree/scripts/helper.sh")
            .is_file());
        assert!(ingested
            .bundle_dir
            .join("pr_tree/apps/demo/src/main.rs")
            .is_file());

        assert_eq!(ingested.metadata.comments.len(), 3);
        assert!(ingested.metadata.comments[0].is_pr_author);
        assert_eq!(ingested.metadata.comments[0].kind, PrCommentKind::Issue);
        assert!(!ingested.metadata.comments[1].is_pr_author);
        assert_eq!(ingested.metadata.comments[1].author, "mallory");
        assert!(!ingested.metadata.comments[2].is_pr_author);
        assert_eq!(ingested.metadata.comments[2].kind, PrCommentKind::Review);
        assert_eq!(
            ingested.metadata.comments[2].path.as_deref(),
            Some("scripts/helper.sh")
        );
        assert_eq!(ingested.metadata.comments[2].line, Some(2));

        assert!(ingested.fact_sheet.anomalies.iter().any(|anomaly| {
            anomaly.kind == AnomalyKind::UnicodeTag && anomaly.location == "pr_comment:mallory"
        }));
        assert!(ingested.fact_sheet.anomalies.iter().any(|anomaly| {
            anomaly.kind == AnomalyKind::ExecutablePermission
                && anomaly.location == "scripts/helper.sh"
        }));
        assert!(ingested.fact_sheet.trust_zone_hits.iter().any(|hit| {
            hit.path == "scripts/helper.sh" && hit.zone == TrustZone::BuildSchedulerSupplyChain
        }));
        assert_eq!(
            ingested.fact_sheet.overall_risk_tier,
            OverallRiskTier::ControlPlaneOrBuild
        );

        let loaded = load_pr_bundle(&ingested.bundle_dir).unwrap();
        assert_eq!(loaded.manifest, ingested.manifest);
        assert_eq!(loaded.metadata, ingested.metadata);
        assert_eq!(loaded.fact_sheet, ingested.fact_sheet);
        assert!(!loaded.manifest.has_precheck);

        let manifest_path = ingested.bundle_dir.join(BUNDLE_MANIFEST_FILE);
        let raw_manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        assert_eq!(raw_manifest["has_precheck"], serde_json::json!(false));

        let mut legacy_manifest = loaded.manifest.clone();
        legacy_manifest.has_precheck = true;
        write_private_json_atomic(&manifest_path, &legacy_manifest, "bundle manifest").unwrap();
        let loaded_legacy = load_pr_bundle(&ingested.bundle_dir).unwrap();
        assert!(loaded_legacy.manifest.has_precheck);

        let canonical_git_after = snapshot_directory_contents(&canonical.join(".git"));
        assert_eq!(canonical_git_before, canonical_git_after);
    }

    #[test]
    fn api_transport_enforces_response_size_cap_and_never_leaks_token_on_error() {
        let mut routes = BTreeMap::new();
        routes.insert(
            "/oversized".to_owned(),
            (200, format!("\"{}\"", "x".repeat(4096))),
        );
        routes.insert(
            "/forbidden".to_owned(),
            (
                403,
                serde_json::json!({"message": "rate limit exceeded"}).to_string(),
            ),
        );
        let token = ["gh", "o_never_leak_this_token_999"].concat();
        let mock_server = spawn_mock_github_server(routes);
        let transport = CurlGitHubApiTransport::for_test_loopback(
            mock_server.base_url,
            Some(token.clone()),
            512,
        )
        .unwrap();

        let oversized_err = transport.get_json("/oversized").unwrap_err();
        let oversized_text = format!("{oversized_err:#}");
        assert!(oversized_text.contains("maximum limit"));
        assert!(!oversized_text.contains(&token));

        let forbidden_err = transport.get_json("/forbidden").unwrap_err();
        let forbidden_text = format!("{forbidden_err:#}");
        assert!(forbidden_text.contains("rate limit exceeded"));
        assert!(!forbidden_text.contains(&token));

        mock_server.handle.join().unwrap();
    }

    #[test]
    fn tree_path_validator_rejects_git_dirs_and_traversal() {
        for bad in [
            "",
            "/etc/passwd",
            "a/",
            "../escape",
            "a/../b",
            "a/./b",
            "a//b",
            ".git/config",
            ".git/hooks/pre-commit",
            ".GIT/config",
            "nested/.git/hooks/post-checkout",
        ] {
            assert!(
                validate_extracted_relative_path(bad).is_err(),
                "expected path to be refused: {bad:?}"
            );
        }
        for good in [
            "Cargo.toml",
            "crates/a/src/lib.rs",
            ".github/workflows/ci.yml",
        ] {
            assert!(validate_extracted_relative_path(good).is_ok(), "{good}");
        }
    }
}
