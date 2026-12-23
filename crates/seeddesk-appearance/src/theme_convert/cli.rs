//! Standalone CLI driver for `seeddesk-theme-convert`.
//!
//! Safety guarantees:
//! - Rejects symlinks and non-regular files (including FIFOs via
//!   `O_NOFOLLOW | O_NONBLOCK`) for `--input` and every pre-existing declared
//!   bundle sidecar, enforcing size bounds (`MAX_THEME_BYTES` for `theme.json`,
//!   bundle budgets for sidecars) and verifying `dev`/`ino` stability across
//!   open.
//! - Verifies (no symlinks, bounded size, exact SHA-256) and copies any
//!   pre-existing declared `bundle` sidecar files (`assets`, `materials`,
//!   `wasm`) found beside `--input` into `--output-dir`, failing cleanly if a
//!   declared sidecar is missing or mismatched.
//! - Rejects symbolic links (including trailing-slash paths and symlinked
//!   ancestor components) and non-directory components in `--output-dir`, as
//!   well as path traversal and symlink components in every sidecar path.
//! - Refuses to write into an existing non-empty `--output-dir` unless
//!   `--force` is explicitly supplied.
//! - Publishes `theme.json` and every sidecar file atomically via exclusive
//!   non-following sibling staging files (`O_NOFOLLOW` + `create_new`), drop
//!   cleanup, and exact-entry `rename`.

use crate::appearance::theme::bundle::{
    validate_relative_asset_path, AssetDecodeBudgets, WasmOriginPolicy, MAX_BUNDLE_TOTAL_BYTES,
    MAX_MATERIAL_WGSL_BYTES,
};
use crate::appearance::theme::bundle_assets::sha256_hex;
use crate::appearance::theme::repository::MAX_THEME_BYTES;
use crate::appearance::theme::Theme;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{convert_legacy_theme, ConvertedTheme};

const USAGE: &str =
    "Usage: seeddesk-theme-convert --input PATH --output-dir DIR [--dry-run] [--force]";

#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
const O_NOFOLLOW: i32 = 0o100_000;
#[cfg(all(
    target_os = "linux",
    not(any(target_arch = "aarch64", target_arch = "arm"))
))]
const O_NOFOLLOW: i32 = 0o400_000;
#[cfg(target_os = "linux")]
const O_NONBLOCK: i32 = 0o4_000;

static STAGE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    Help,
    Run(CliConfig),
}

#[derive(Debug, PartialEq, Eq)]
struct CliConfig {
    input: PathBuf,
    output_dir: PathBuf,
    dry_run: bool,
    force: bool,
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<CliAction, String> {
    let mut input: Option<PathBuf> = None;
    let mut output_dir: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut force = false;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let Some(flag) = arg.to_str() else {
            return Err(format!("Unexpected non-UTF-8 argument.\n{USAGE}"));
        };
        match flag {
            "-h" | "--help" => {
                return Ok(CliAction::Help);
            }
            "--input" => {
                let value = iter
                    .next()
                    .ok_or_else(|| format!("--input requires a file path.\n{USAGE}"))?;
                if value.is_empty() {
                    return Err(format!("--input path must not be empty.\n{USAGE}"));
                }
                if input.replace(PathBuf::from(value)).is_some() {
                    return Err(format!("--input may only be specified once.\n{USAGE}"));
                }
            }
            "--output-dir" => {
                let value = iter
                    .next()
                    .ok_or_else(|| format!("--output-dir requires a directory path.\n{USAGE}"))?;
                if value.is_empty() {
                    return Err(format!("--output-dir path must not be empty.\n{USAGE}"));
                }
                if output_dir.replace(PathBuf::from(value)).is_some() {
                    return Err(format!("--output-dir may only be specified once.\n{USAGE}"));
                }
            }
            "--dry-run" => dry_run = true,
            "--force" => force = true,
            other => {
                return Err(format!("Unknown argument {other:?}.\n{USAGE}"));
            }
        }
    }

    let input = input.ok_or_else(|| format!("Missing required --input PATH.\n{USAGE}"))?;
    let output_dir =
        output_dir.ok_or_else(|| format!("Missing required --output-dir DIR.\n{USAGE}"))?;

    Ok(CliAction::Run(CliConfig {
        input,
        output_dir,
        dry_run,
        force,
    }))
}

fn open_regular_nofollow_nonblock(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        options.custom_flags(O_NOFOLLOW | O_NONBLOCK);
    }
    options.open(path)
}

fn format_byte_limit(max_bytes: u64) -> String {
    if max_bytes == MAX_THEME_BYTES as u64 {
        "512 KiB".to_owned()
    } else {
        format!("{max_bytes} byte")
    }
}

/// Reads a bounded regular file, refusing trailing slashes, symlinks,
/// non-regular files (including FIFOs via `O_NOFOLLOW | O_NONBLOCK`), files
/// exceeding `max_bytes`, and TOCTOU swaps across open.
fn read_bounded_regular_file(path: &Path, max_bytes: u64, label: &str) -> Result<Vec<u8>, String> {
    if path.as_os_str().as_bytes().ends_with(b"/") {
        return Err(format!(
            "The {label} {} must be a regular file.",
            path.display()
        ));
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|error| format!("Could not inspect {label} {}: {error}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "Refusing to read symbolic link {} for {label}; pass the file itself.",
            path.display()
        ));
    }
    if !meta.file_type().is_file() {
        return Err(format!(
            "The {label} {} must be a regular file.",
            path.display()
        ));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "The {label} {} is {} bytes, exceeding the {} limit.",
            path.display(),
            meta.len(),
            format_byte_limit(max_bytes)
        ));
    }
    let file = open_regular_nofollow_nonblock(path)
        .map_err(|error| format!("Could not open {label} {}: {error}", path.display()))?;
    let opened = file.metadata().map_err(|error| {
        format!(
            "Could not inspect opened {label} {}: {error}",
            path.display()
        )
    })?;
    if !opened.is_file() || opened.dev() != meta.dev() || opened.ino() != meta.ino() {
        return Err(format!(
            "The {label} {} changed while it was opened.",
            path.display()
        ));
    }
    let cap = usize::try_from(opened.len().min(max_bytes)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(cap);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Could not read {label} {}: {error}", path.display()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "The {label} {} exceeds the {} limit.",
            path.display(),
            format_byte_limit(max_bytes)
        ));
    }
    Ok(bytes)
}

/// Resolves a validated relative bundle path inside `input_dir`, refusing any
/// symlink or non-directory ancestor component inside the input bundle tree.
fn resolve_safe_input_sidecar(input_dir: &Path, rel_path: &str) -> Result<PathBuf, String> {
    validate_relative_asset_path(rel_path)?;
    let components: Vec<&str> = rel_path.split('/').collect();
    let mut current = input_dir.to_path_buf();
    for (idx, component) in components.iter().enumerate() {
        current.push(component);
        let is_last = idx + 1 == components.len();
        let meta = fs::symlink_metadata(&current).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                format!(
                    "Declared bundle sidecar {rel_path:?} was not found at {}; keep pre-existing bundle files beside the input theme.json.",
                    current.display()
                )
            } else {
                format!(
                    "Could not inspect bundle sidecar path {}: {error}",
                    current.display()
                )
            }
        })?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Refusing to follow symbolic link at {} for bundle sidecar {rel_path:?}.",
                current.display()
            ));
        }
        if is_last {
            if !meta.file_type().is_file() {
                return Err(format!(
                    "Declared bundle sidecar {} must be a regular file.",
                    current.display()
                ));
            }
        } else if !meta.file_type().is_dir() {
            return Err(format!(
                "Declared bundle sidecar directory component {} is not a directory.",
                current.display()
            ));
        }
    }
    Ok(current)
}

struct DeclaredSidecar {
    rel_path: String,
    expected_sha256: String,
    max_bytes: u64,
    label: String,
}

struct ExistingSidecars {
    files: BTreeMap<String, Vec<u8>>,
    warnings: Vec<String>,
}

/// Loads, bounds-checks, and SHA-256-verifies any pre-existing declared bundle
/// sidecar files (`materials`, `assets`, `wasm`) beside `input_path` that were
/// not newly synthesized during conversion.
fn collect_existing_bundle_sidecars(
    input_path: &Path,
    converted: &ConvertedTheme,
) -> Result<ExistingSidecars, String> {
    let parsed = Theme::parse(&converted.theme_json)?;
    let Some(bundle) = parsed.bundle.as_ref() else {
        return Ok(ExistingSidecars {
            files: BTreeMap::new(),
            warnings: Vec::new(),
        });
    };

    let input_dir = input_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let mut required: Vec<DeclaredSidecar> = Vec::new();
    for material in &bundle.materials {
        required.push(DeclaredSidecar {
            rel_path: material.wgsl_path.clone(),
            expected_sha256: material.sha256.clone(),
            max_bytes: MAX_MATERIAL_WGSL_BYTES,
            label: format!("bundle material {:?}", material.id),
        });
    }
    for asset in &bundle.assets {
        let cap = asset.max_bytes.min(asset.kind.max_allowed_bytes());
        required.push(DeclaredSidecar {
            rel_path: asset.path.clone(),
            expected_sha256: asset.sha256.clone(),
            max_bytes: cap,
            label: format!("bundle {} asset {:?}", asset.kind.described(), asset.id),
        });
    }
    let mut warnings = Vec::new();
    if let Some(wasm) = &bundle.wasm {
        if wasm.sha256.is_empty() {
            warnings.push(format!(
                "The WebAssembly module {:?} is compiled along with SeedDesk and is not copied; a theme of your own ships the module and names its SHA-256.",
                wasm.path
            ));
        } else {
            required.push(DeclaredSidecar {
                rel_path: wasm.path.clone(),
                expected_sha256: wasm.sha256.clone(),
                max_bytes: AssetDecodeBudgets::DEFAULT.max_wasm_bytes,
                label: "bundle WebAssembly module".to_owned(),
            });
        }
        if let WasmOriginPolicy::HermeticSourceBuild {
            source_manifest, ..
        } = &wasm.origin
        {
            warnings.push(format!(
                "Theme bundle declares hermetic WASM source manifest {source_manifest:?}; the compiled module {:?} is copied automatically, while source build files must be copied separately if moving to a new output directory.",
                wasm.path
            ));
        }
    }

    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_bytes: u64 = 0;

    for item in required {
        validate_relative_asset_path(&item.rel_path)?;
        if let Some(emitted) = converted.sidecar_files.get(&item.rel_path) {
            let actual = sha256_hex(emitted);
            if actual != item.expected_sha256 {
                return Err(format!(
                    "Emitted sidecar {:?} for {} hashed to {actual}, expected {}.",
                    item.rel_path, item.label, item.expected_sha256
                ));
            }
            continue;
        }
        if let Some(existing) = files.get(&item.rel_path) {
            let actual = sha256_hex(existing);
            if actual != item.expected_sha256 {
                return Err(format!(
                    "Existing {} at {:?} hashed to {actual}, but manifest declares {}.",
                    item.label, item.rel_path, item.expected_sha256
                ));
            }
            continue;
        }
        let source_path = resolve_safe_input_sidecar(input_dir, &item.rel_path)?;
        let bytes = read_bounded_regular_file(&source_path, item.max_bytes, &item.label)?;
        total_bytes = total_bytes
            .checked_add(bytes.len() as u64)
            .filter(|sum| *sum <= MAX_BUNDLE_TOTAL_BYTES)
            .ok_or_else(|| {
                format!(
                    "Pre-existing bundle sidecar files exceed the {MAX_BUNDLE_TOTAL_BYTES} byte bundle total limit."
                )
            })?;
        let actual = sha256_hex(&bytes);
        if actual != item.expected_sha256 {
            return Err(format!(
                "Existing {} at {} has SHA-256 {actual}, but manifest declares {}.",
                item.label,
                source_path.display(),
                item.expected_sha256
            ));
        }
        files.insert(item.rel_path, bytes);
    }

    Ok(ExistingSidecars { files, warnings })
}

/// Validates `--output-dir` without trailing-slash symlink bypasses, refuses
/// any existing symlink component (target or ancestor) or non-directory
/// component, enforces non-empty protection without `--force`, creates only
/// missing trailing directories one component at a time, and returns the
/// canonical directory path.
fn prepare_output_dir(output_dir: &Path, force: bool) -> Result<PathBuf, String> {
    let components: Vec<Component<'_>> = output_dir.components().collect();
    if components.is_empty() {
        return Err("Output directory path must not be empty.".to_owned());
    }

    // Pass 1 (read-only): inspect every existing prefix component without
    // creating any directory on failure. `Path::components()` strips trailing
    // slashes and redundant `.` components so `link/` and `link/.` inspect
    // `link` itself with `symlink_metadata`.
    let mut prefix = PathBuf::new();
    let mut missing_from: Option<usize> = None;

    for (idx, component) in components.iter().enumerate() {
        prefix.push(component.as_os_str());
        if matches!(component, Component::RootDir) {
            continue;
        }
        match fs::symlink_metadata(&prefix) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let kind = if idx + 1 == components.len() {
                        "output directory"
                    } else {
                        "output directory ancestor"
                    };
                    return Err(format!(
                        "Refusing to follow symbolic link {kind} {}.",
                        prefix.display()
                    ));
                }
                if !meta.file_type().is_dir() {
                    return Err(format!(
                        "Output path component {} exists and is not a directory.",
                        prefix.display()
                    ));
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                missing_from = Some(idx);
                break;
            }
            Err(error) => {
                return Err(format!(
                    "Could not inspect output directory component {}: {error}",
                    prefix.display()
                ));
            }
        }
    }

    if let Some(start_idx) = missing_from {
        if components[start_idx..]
            .iter()
            .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(format!(
                "Output directory {} must not traverse '..' through non-existent directories.",
                output_dir.display()
            ));
        }

        // Pass 2: create missing trailing components one-by-one and re-verify
        // each created directory is not a symbolic link.
        let mut create_path = PathBuf::new();
        for component in &components[..start_idx] {
            create_path.push(component.as_os_str());
        }
        for component in &components[start_idx..] {
            create_path.push(component.as_os_str());
            fs::create_dir(&create_path).map_err(|create_err| {
                format!(
                    "Could not create output directory {}: {create_err}",
                    create_path.display()
                )
            })?;
            let meta = fs::symlink_metadata(&create_path).map_err(|inspect_err| {
                format!(
                    "Could not inspect created output directory {}: {inspect_err}",
                    create_path.display()
                )
            })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(format!(
                    "Output path {} is not a regular directory.",
                    create_path.display()
                ));
            }
        }
        prefix = create_path;
    } else {
        let mut entries = fs::read_dir(&prefix).map_err(|error| {
            format!(
                "Could not inspect output directory {}: {error}",
                prefix.display()
            )
        })?;
        if entries.next().is_some() && !force {
            return Err(format!(
                "Output directory {} is not empty; pass --force to overwrite.",
                prefix.display()
            ));
        }
    }

    prefix.canonicalize().map_err(|error| {
        format!(
            "Could not resolve output directory {}: {error}",
            prefix.display()
        )
    })
}

/// Validates `rel_path` strictly beneath `canon_root`, creates missing regular
/// parent subdirectories while refusing any symlink component, and returns the
/// exact target file path.
fn resolve_safe_output_path(canon_root: &Path, rel_path: &str) -> Result<PathBuf, String> {
    validate_relative_asset_path(rel_path)?;
    let components: Vec<&str> = rel_path.split('/').collect();
    let mut current = canon_root.to_path_buf();
    for (idx, component) in components.iter().enumerate() {
        current.push(component);
        let is_last = idx + 1 == components.len();
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "Refusing to follow symbolic link at {} inside output directory.",
                        current.display()
                    ));
                }
                if is_last {
                    if !meta.file_type().is_file() {
                        return Err(format!(
                            "Output target {} exists and is not a regular file.",
                            current.display()
                        ));
                    }
                } else if !meta.file_type().is_dir() {
                    return Err(format!(
                        "Output path component {} exists and is not a directory.",
                        current.display()
                    ));
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if !is_last {
                    fs::create_dir(&current).map_err(|create_err| {
                        format!(
                            "Could not create directory {}: {create_err}",
                            current.display()
                        )
                    })?;
                }
            }
            Err(error) => {
                return Err(format!(
                    "Could not inspect output path {}: {error}",
                    current.display()
                ));
            }
        }
    }
    let parent = current
        .parent()
        .ok_or_else(|| format!("Output path {} has no parent directory.", current.display()))?;
    let canon_parent = parent.canonicalize().map_err(|error| {
        format!(
            "Could not resolve parent directory {}: {error}",
            parent.display()
        )
    })?;
    if !canon_parent.starts_with(canon_root) {
        return Err(format!(
            "Refusing to write outside output directory ({rel_path:?})."
        ));
    }
    Ok(current)
}

struct StageGuard {
    path: PathBuf,
    active: bool,
}

impl StageGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for StageGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Atomically publishes `bytes` to `target` without following any symlink at
/// the destination name (equivalent to `seeddesk_atomic_file::Replacing::create_exact`,
/// implemented directly here because `seeddesk-atomic-file` is a
/// `[dev-dependencies]`-only crate in `seeddesk-appearance` and `seeddesk-ui`).
fn write_file_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("Output path {} has no parent directory.", target.display()))?;
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("Output path {} has no valid filename.", target.display()))?;
    let pid = std::process::id();
    for _ in 0_u32..64 {
        let seq = STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let stage = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(target_os = "linux")]
        {
            options.custom_flags(O_NOFOLLOW);
        }
        match options.open(&stage) {
            Ok(mut file) => {
                let mut guard = StageGuard::new(stage.clone());
                let write_res = file.write_all(bytes).and_then(|()| file.flush());
                drop(file);
                if let Err(error) = write_res {
                    return Err(format!("Could not write {}: {error}", target.display()));
                }
                if let Err(error) = fs::rename(&stage, target) {
                    return Err(format!("Could not publish {}: {error}", target.display()));
                }
                guard.disarm();
                return Ok(());
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "Could not stage temporary file for {}: {error}",
                    target.display()
                ));
            }
        }
    }
    Err(format!(
        "Could not allocate a unique temporary file for {}.",
        target.display()
    ))
}

/// Read-only preflight check for `rel_path` inside `canon_root`: refuses any
/// existing symlink, non-directory intermediate component, or non-regular final
/// target before any file is written.
fn precheck_output_target(canon_root: &Path, rel_path: &str) -> Result<(), String> {
    validate_relative_asset_path(rel_path)?;
    let components: Vec<&str> = rel_path.split('/').collect();
    let mut current = canon_root.to_path_buf();
    for (idx, component) in components.iter().enumerate() {
        current.push(component);
        let is_last = idx + 1 == components.len();
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "Refusing to follow symbolic link at {} inside output directory.",
                        current.display()
                    ));
                }
                if is_last {
                    if !meta.file_type().is_file() {
                        return Err(format!(
                            "Output target {} exists and is not a regular file.",
                            current.display()
                        ));
                    }
                } else if !meta.file_type().is_dir() {
                    return Err(format!(
                        "Output path component {} exists and is not a directory.",
                        current.display()
                    ));
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => break,
            Err(error) => {
                return Err(format!(
                    "Could not inspect output path {}: {error}",
                    current.display()
                ));
            }
        }
    }
    Ok(())
}

fn write_converted_theme(
    output_dir: &Path,
    force: bool,
    converted: &ConvertedTheme,
    preserved_sidecars: &BTreeMap<String, Vec<u8>>,
) -> Result<(), String> {
    // Validate every sidecar path before touching the filesystem so a bad path
    // never leaves partial output.
    for rel_path in converted
        .sidecar_files
        .keys()
        .chain(preserved_sidecars.keys())
    {
        validate_relative_asset_path(rel_path)?;
    }
    let canon_root = prepare_output_dir(output_dir, force)?;
    for rel_path in preserved_sidecars
        .keys()
        .chain(converted.sidecar_files.keys())
        .map(String::as_str)
        .chain(std::iter::once("theme.json"))
    {
        precheck_output_target(&canon_root, rel_path)?;
    }
    for (rel_path, bytes) in preserved_sidecars {
        let target = resolve_safe_output_path(&canon_root, rel_path)?;
        write_file_atomic(&target, bytes)?;
    }
    for (rel_path, bytes) in &converted.sidecar_files {
        let target = resolve_safe_output_path(&canon_root, rel_path)?;
        write_file_atomic(&target, bytes)?;
    }
    let manifest_target = resolve_safe_output_path(&canon_root, "theme.json")?;
    write_file_atomic(&manifest_target, converted.theme_json.as_bytes())?;
    Ok(())
}

fn format_summary(
    config: &CliConfig,
    converted: &ConvertedTheme,
    preserved_sidecars: &BTreeMap<String, Vec<u8>>,
    extra_warnings: &[String],
) -> String {
    let report = &converted.report;
    let mut out = String::new();
    let mode = if config.dry_run {
        "Dry run (no files written)"
    } else {
        "Converted theme written"
    };
    let preserved_clause = if preserved_sidecars.is_empty() {
        String::new()
    } else {
        format!(", {} preserved bundle sidecar(s)", preserved_sidecars.len())
    };
    let _ = writeln!(
        out,
        "{mode}: {} change(s), {} sidecar material(s){preserved_clause}, {} byte(s) in theme.json{}.",
        report.converted_count,
        report.emitted_materials.len(),
        converted.theme_json.len(),
        if report.used_compact_json {
            " (compact JSON)"
        } else {
            ""
        }
    );
    if !config.dry_run {
        let _ = writeln!(out, "Output directory: {}", config.output_dir.display());
    }
    if !report.converted.is_empty() {
        out.push_str("Converted fields:\n");
        for item in &report.converted {
            let _ = writeln!(out, "  - {item}");
        }
    }
    if !report.emitted_materials.is_empty() {
        out.push_str("Emitted WGSL materials:\n");
        for material in &report.emitted_materials {
            let _ = writeln!(
                out,
                "  - {} ({} bytes, sha256 {})",
                material.wgsl_path, material.byte_len, material.sha256
            );
        }
    }
    if !preserved_sidecars.is_empty() {
        out.push_str("Preserved existing bundle sidecars:\n");
        for (rel_path, bytes) in preserved_sidecars {
            let _ = writeln!(out, "  - {rel_path} ({} bytes)", bytes.len());
        }
    }
    if !report.warnings.is_empty() || !extra_warnings.is_empty() {
        out.push_str("Warnings / manual migration notes:\n");
        for warning in report.warnings.iter().chain(extra_warnings.iter()) {
            let _ = writeln!(out, "  - {warning}");
        }
    }
    out
}

/// Runs `seeddesk-theme-convert` on the given command-line arguments (excluding
/// `argv[0]`), returning the human-readable summary (or usage text for
/// `--help`) on success.
pub fn run_cli_args(args: impl IntoIterator<Item = OsString>) -> Result<String, String> {
    let config = match parse_args(args)? {
        CliAction::Help => return Ok(format!("{USAGE}\n")),
        CliAction::Run(config) => config,
    };
    let input_bytes =
        read_bounded_regular_file(&config.input, MAX_THEME_BYTES as u64, "input theme")?;
    let converted = convert_legacy_theme(&input_bytes)?;
    let existing = collect_existing_bundle_sidecars(&config.input, &converted)?;
    if !config.dry_run {
        write_converted_theme(
            &config.output_dir,
            config.force,
            &converted,
            &existing.files,
        )?;
    }
    Ok(format_summary(
        &config,
        &converted,
        &existing.files,
        &existing.warnings,
    ))
}

/// Process entry point for `seeddesk-theme-convert`.
pub fn main() -> std::process::ExitCode {
    match run_cli_args(std::env::args_os().skip(1)) {
        Ok(summary) => {
            print!("{summary}");
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("Theme conversion failed: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
