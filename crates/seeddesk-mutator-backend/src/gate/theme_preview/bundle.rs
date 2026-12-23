//! Theme Bundle 2.0 files: their verification against the theme's own
//! declarations and their atomic materialization into a bundle directory.
//!
//! Installation (`repository::bundle_dir`) and preview
//! (`repository::preview_bundle_dir`) share this, so the renderer finds the
//! same shape in both: the exact theme source as `theme.json` beside every
//! declared file at its declared path, each hashing to its declared SHA-256.

use seeddesk_asset_repositories::assets::{valid_file, SourceError};
use seeddesk_asset_repositories::capabilities::{ThemePermission, ThemePermissions};
use seeddesk_ui::appearance::theme::{
    bundle::{
        budgets_for_trust, validate_relative_asset_path, AssetDecodeBudgets, BundleAsset,
        BundleAssetKind, ModuleDigest, ThemeBundleSpec, WasmTrustContext, MAX_BUNDLE_MATERIALS,
        MAX_MATERIAL_WGSL_BYTES,
    },
    bundle_assets::{
        size_text, validate_background_image_png, validate_bundle_font, validate_sample_audio_wav,
        validate_wasm_header, validate_wav_audio, AssetCheckError, AssetCheckKind,
        BundleBudgetTracker,
    },
    repository::{RequestedAccess, BUNDLE_MANIFEST_FILE, MAX_THEME_BYTES},
    sounds::Sounds,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::CString,
    fs,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::Path,
};

/// Max total bytes per bundle under `budgets`: the renderer applies `max_bundle_total_bytes` to
/// assets alone, so materials and the WASM module are added at their limits so valid bundles are
/// never refused here.
pub(crate) const fn total_limit(budgets: &AssetDecodeBudgets) -> u64 {
    budgets.max_bundle_total_bytes
        + MAX_BUNDLE_MATERIALS as u64 * MAX_MATERIAL_WGSL_BYTES
        + budgets.max_wasm_bytes
}

/// The most bytes any bundle's files may hold together, whatever its trust:
/// the [`total_limit`] of the default budgets, which no trust exceeds.
pub(crate) const MAX_TOTAL_BYTES: u64 = total_limit(&AssetDecodeBudgets::DEFAULT);

/// Max bytes per asset (`min(declared max_bytes, trust budget)`); validated themes never exceed
/// default budgets, so SeedDesk and co-developed themes use the exact declared limit.
pub(crate) fn asset_limit(asset: &BundleAsset, budgets: &AssetDecodeBudgets) -> u64 {
    asset.max_bytes.min(budgets.max_file_bytes(asset.kind))
}

fn offered_by(trust: WasmTrustContext) -> &'static str {
    match trust {
        WasmTrustContext::ExternalRepository { .. } => "a theme from an external repository",
        WasmTrustContext::CoDevRepository { .. } => "a theme from a co-developed repository",
        WasmTrustContext::BuiltInTheme => "a theme built into SeedDesk",
    }
}

/// Directory names a materialization stages in or retires through. They sit
/// beside the commit directory and are never a commit themselves.
const STAGING_PREFIX: &str = ".staging-";
const RETIRED_PREFIX: &str = ".retired-";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Declared {
    pub path: String,
    pub sha256: String,
    /// The most bytes a reader takes: what the declaration allows, within
    /// the default budgets. Reading never allocates more.
    pub read_limit: u64,
    /// The most bytes the file may hold for the theme's trust; [`check`]
    /// refuses more after reading.
    pub limit: u64,
    /// Who `limit` binds when the theme's trust rather than its declaration
    /// set it, as a refusal names them: "a texture in a theme from an
    /// external repository".
    pub limited_by: Option<String>,
}

/// Verified bundle file bytes by their declared path.
pub(crate) type Files = BTreeMap<String, Vec<u8>>;

/// Returns distinct declared files with renderer-aligned limits (`budgets_for_trust`); refuses
/// paths leaving the package, naming the theme source, conflicting duplicates, or file/folder
/// collisions.
pub(crate) fn declared(
    bundle: &ThemeBundleSpec,
    trust: WasmTrustContext,
) -> Result<Vec<Declared>, String> {
    let budgets = budgets_for_trust(trust);
    let default = AssetDecodeBudgets::DEFAULT;
    let mut by_path: BTreeMap<String, Declared> = BTreeMap::new();
    let entries = bundle
        .assets
        .iter()
        .map(|asset| {
            let read_limit = asset_limit(asset, &default);
            let limit = asset_limit(asset, &budgets);
            let limited_by = (limit < read_limit)
                .then(|| format!("a {} in {}", asset.kind.described(), offered_by(trust)));
            (&asset.path, &asset.sha256, read_limit, limit, limited_by)
        })
        .chain(bundle.materials.iter().map(|material| {
            (
                &material.wgsl_path,
                &material.sha256,
                MAX_MATERIAL_WGSL_BYTES,
                MAX_MATERIAL_WGSL_BYTES,
                None,
            )
        }))
        .chain(bundle.wasm.iter().map(|module| {
            let limit = budgets.max_wasm_bytes;
            let limited_by = (limit < default.max_wasm_bytes)
                .then(|| format!("the WebAssembly module of {}", offered_by(trust)));
            (
                &module.path,
                &module.sha256,
                default.max_wasm_bytes,
                limit,
                limited_by,
            )
        }));
    for (path, sha256, read_limit, limit, limited_by) in entries {
        validate_relative_asset_path(path)
            .map_err(|reason| format!("The theme bundle cannot be installed: {reason}"))?;
        if path == BUNDLE_MANIFEST_FILE {
            return Err(format!(
                "The theme bundle file {path:?} would replace the theme itself; give it another name."
            ));
        }
        match by_path.get_mut(path.as_str()) {
            Some(existing) if existing.sha256 == *sha256 => {
                existing.read_limit = existing.read_limit.min(read_limit);
                if limit < existing.limit {
                    existing.limit = limit;
                    existing.limited_by = limited_by;
                }
            }
            Some(_) => {
                return Err(format!(
                    "The theme bundle names the file {path:?} twice with different SHA-256 values."
                ));
            }
            None => {
                by_path.insert(
                    path.clone(),
                    Declared {
                        path: path.clone(),
                        sha256: sha256.clone(),
                        read_limit,
                        limit,
                        limited_by,
                    },
                );
            }
        }
    }
    // Sorted paths put "a" right before every "a/…"; a file cannot also be
    // the folder holding another file.
    let paths = by_path.keys().collect::<Vec<_>>();
    for (index, path) in paths.iter().enumerate() {
        let folder = format!("{path}/");
        if paths[index + 1..]
            .iter()
            .take_while(|other| other.starts_with(path.as_str()))
            .any(|other| other.starts_with(&folder))
        {
            return Err(format!(
                "The theme bundle uses {path:?} both as a file and as a folder."
            ));
        }
    }
    Ok(by_path.into_values().collect())
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    seeddesk_core::digest::hex(Sha256::digest(bytes))
}

/// Must inspect raw original theme bytes rather than re-serialized parsed theme to preserve
/// identity.
pub(crate) fn requested_access(
    permissions: &ThemePermissions,
    source: &[u8],
) -> Option<RequestedAccess> {
    if permissions.0.is_empty() {
        return None;
    }
    let mut request = RequestedAccess {
        source_sha256: sha256_hex(source),
        run_module: false,
        draw_overlay: false,
        read_screen: false,
        read_pointer: false,
        react_to_windows: false,
        deform_windows: false,
        link_controls: false,
    };
    for permission in &permissions.0 {
        match permission {
            ThemePermission::RunModule => request.run_module = true,
            ThemePermission::DrawOverlay => request.draw_overlay = true,
            ThemePermission::ReadScreen => request.read_screen = true,
            ThemePermission::ReadPointer => request.read_pointer = true,
            ThemePermission::ReactToWindows => request.react_to_windows = true,
            ThemePermission::DeformWindows => request.deform_windows = true,
            ThemePermission::LinkControls => request.link_controls = true,
        }
    }
    Some(request)
}

fn check(declared: &Declared, bytes: &[u8]) -> Result<(), String> {
    let len = bytes.len() as u64;
    if len > declared.limit {
        return Err(match &declared.limited_by {
            Some(whose) => format!(
                "The theme bundle file {:?} holds {}, more than the {} {whose} may hold.",
                declared.path,
                size_text(len),
                size_text(declared.limit)
            ),
            None => format!(
                "The theme bundle file {:?} holds more than its limit of {}.",
                declared.path,
                size_text(declared.limit)
            ),
        });
    }
    if sha256_hex(bytes) != declared.sha256 {
        return Err(format!(
            "The theme bundle file {:?} does not match the SHA-256 the theme declares for it.",
            declared.path
        ));
    }
    Ok(())
}

/// Why a program, a WebAssembly module, of an external repository's theme may
/// not run, as a refusal tells the person.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProgramRefusal {
    /// The theme would be installed, and the person approved no commit
    /// holding it.
    NotApproved,
    /// The theme would be installed from the approved commit, and nothing
    /// records that its program was approved with it.
    Unrecorded,
    /// The theme would be installed, and which programs the person approved
    /// cannot be read.
    Unreadable,
    /// It is previewed from a repository listed as external.
    Preview,
    /// It is previewed from a repository the list does not name.
    PreviewUnlisted,
    /// It is previewed while the list cannot be read.
    PreviewUnreadable,
}

impl ProgramRefusal {
    fn preview(self) -> bool {
        match self {
            Self::NotApproved | Self::Unrecorded | Self::Unreadable => false,
            Self::Preview | Self::PreviewUnlisted | Self::PreviewUnreadable => true,
        }
    }

    fn sentence(self) -> &'static str {
        match self {
            Self::NotApproved => {
                "The theme brings a small program. A program from an external repository runs \
                 only after you approve a commit holding exactly that program in Settings, under \
                 Asset Repositories."
            }
            Self::Unrecorded => {
                "The theme brings a small program, and SeedDesk has no record of you approving \
                 it. Approve the commit again in Settings, under Asset Repositories, to install \
                 the theme."
            }
            Self::Unreadable => {
                "The theme brings a small program, and SeedDesk cannot read which programs you \
                 approved. Move the file ~/.config/seeddesk/app-repository-theme-modules.json \
                 away, then approve the commit again in Settings, under Asset Repositories."
            }
            Self::Preview => {
                "The theme brings a small program, and a preview never runs a program from an \
                 external repository."
            }
            Self::PreviewUnlisted => {
                "The theme brings a small program, and its repository is not in your list of \
                 Asset Repositories. A preview runs a program only from a repository listed there \
                 as your development repository."
            }
            Self::PreviewUnreadable => {
                "The theme brings a small program, and SeedDesk cannot read your list of Asset \
                 Repositories. A preview runs a program only from a repository listed there as \
                 your development repository."
            }
        }
    }
}

/// How a theme is offered: the trust its bundle is held to, and why its
/// program may not run when that trust is an external repository's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Offered {
    pub trust: WasmTrustContext,
    pub program: ProgramRefusal,
}

impl From<WasmTrustContext> for Offered {
    /// A theme offered for installation.
    fn from(trust: WasmTrustContext) -> Self {
        Self {
            trust,
            program: ProgramRefusal::NotApproved,
        }
    }
}

fn check_program(bundle: &ThemeBundleSpec, offered: Offered) -> Result<(), String> {
    let Some(module) = &bundle.wasm else {
        return Ok(());
    };
    module
        .origin
        .check_allowed(offered.trust, &module.sha256)
        .map_err(|reason| match offered.trust {
            WasmTrustContext::ExternalRepository {
                approved_module,
                sighted: _,
            } if approved_module.is_none()
                || approved_module != ModuleDigest::parse(&module.sha256) =>
            {
                match approved_module {
                    Some(_) if !offered.program.preview() => OTHER_PROGRAM,
                    _ => offered.program.sentence(),
                }
                .to_owned()
            }
            _ => format!("The program the theme brings may not run: {reason}"),
        })
}

pub(crate) const OTHER_PROGRAM: &str =
    "SeedDesk has a record of you approving another small program for the theme than the one it \
     brings. Approve the commit again in Settings, under Asset Repositories, to install the theme.";

/// Explains why an unapproved installation theme's WASM could never run even if approved (invalid
/// module or excluded by `seeddesk_asset_repositories::capabilities`) instead of prompting for
/// impossible approval; reads only the program.
fn unapprovable(
    bundle: &ThemeBundleSpec,
    offered: Offered,
    read: &mut impl FnMut(&Declared) -> Result<Vec<u8>, SourceError>,
) -> Result<(), SourceError> {
    let (Some(module), WasmTrustContext::ExternalRepository { .. }, false) =
        (&bundle.wasm, offered.trust, offered.program.preview())
    else {
        return Ok(());
    };
    let approved = WasmTrustContext::ExternalRepository {
        approved_module: ModuleDigest::parse(&module.sha256),
        sighted: false,
    };
    check_trust(bundle, approved.into()).map_err(SourceError::Refused)?;
    if !valid_file(&module.path) {
        return Err(SourceError::Refused(format!(
            "The program file {:?} in the theme bundle has a name SeedDesk does not accept.",
            module.path
        )));
    }
    let Some(declared) = declared(bundle, offered.trust)
        .map_err(SourceError::Refused)?
        .into_iter()
        .find(|declared| declared.path == module.path)
    else {
        return Ok(());
    };
    let bytes = read(&declared)?;
    if bytes.starts_with(b"version https://git-lfs") {
        return Err(SourceError::Refused(format!(
            "The program file {:?} in the theme bundle is only a Git LFS pointer. SeedDesk reads \
             a theme's program from the commit itself.",
            module.path
        )));
    }
    // The size first, as a program over it is refused whatever it holds, and
    // the contents before the hash the theme declares for them.
    if bytes.len() as u64 <= declared.limit
        && validate_wasm_header(&bytes, &budgets_for_trust(offered.trust)).is_err()
    {
        return Err(SourceError::Refused(format!(
            "The WebAssembly module file {:?} in the theme bundle is damaged or not in a \
             supported format.",
            module.path
        )));
    }
    check(&declared, &bytes).map_err(SourceError::Refused)
}

/// Refuses a bundle the renderer refuses for where its theme came from
/// before reading any of its files: a repository theme claiming a module
/// built into SeedDesk, and a module that may not run from there.
fn check_trust(bundle: &ThemeBundleSpec, offered: Offered) -> Result<(), String> {
    if !matches!(offered.trust, WasmTrustContext::BuiltInTheme) {
        bundle.validate_for_repository()?;
    }
    check_program(bundle, offered)
}

fn check_asset_count(bundle: &ThemeBundleSpec, trust: WasmTrustContext) -> Result<(), String> {
    let most = budgets_for_trust(trust).max_bundle_asset_count;
    if bundle.assets.len() > most {
        return Err(format!(
            "The theme bundle lists {} files; {} may list at most {most}.",
            bundle.assets.len(),
            offered_by(trust)
        ));
    }
    Ok(())
}

/// Refuses verified `files` whose assets, counted as the renderer counts
/// them, hold more together than `trust` allows, or whose files together
/// exceed the [`total_limit`].
fn check_totals(
    bundle: &ThemeBundleSpec,
    trust: WasmTrustContext,
    files: &Files,
) -> Result<(), String> {
    let budgets = budgets_for_trust(trust);
    let total = files.values().fold(0_u64, |total, bytes| {
        total.saturating_add(bytes.len() as u64)
    });
    if total > total_limit(&budgets) {
        return Err(format!(
            "The theme bundle's files together hold more than {}.",
            size_text(total_limit(&budgets))
        ));
    }
    let assets = bundle.assets.iter().fold(0_u64, |total, asset| {
        total.saturating_add(files.get(&asset.path).map_or(0, |bytes| bytes.len() as u64))
    });
    if assets > budgets.max_bundle_total_bytes {
        return Err(format!(
            "The pictures, fonts, meshes, sounds and text documents of the theme bundle together hold more than {}, the most {} may hold.",
            size_text(budgets.max_bundle_total_bytes),
            offered_by(trust)
        ));
    }
    Ok(())
}

/// Runs `seeddesk-appearance`'s header checks (images, SVG via `seeddesk-scene`'s path parser,
/// fonts, sounds, WASM, and cumulative texture memory) in bundle order under `trust`'s budgets.
fn check_headers(
    bundle: &ThemeBundleSpec,
    sounds: Option<&Sounds>,
    trust: WasmTrustContext,
    files: &Files,
) -> Result<(), String> {
    let budgets = budgets_for_trust(trust);
    // A file past a budget is refused with that budget, which the person can
    // act on; a damaged one in plain words, its detail kept for developers.
    let refused = |path: &str, what: &str, reason: AssetCheckError| {
        let (logged_path, logged_reason) = match trust {
            WasmTrustContext::ExternalRepository { .. } => (
                crate::external_repository_text(path),
                crate::external_repository_text(&reason.to_string()),
            ),
            _ => (format!("{path:?}"), format!("{:?}", reason.to_string())),
        };
        let _ = crate::diagnostic_line(format!(
            "mutator_theme_bundle_file_refused path={logged_path} over_limit={} reason={logged_reason}\n",
            reason.is_over_limit(),
        ));
        match reason.kind() {
            AssetCheckKind::Damaged => {
                return format!(
                    "The {what} file {path:?} in the theme bundle is damaged or not in a \
                     supported format."
                );
            }
            AssetCheckKind::Refused(plain) => {
                return format!("The {what} file {path:?} in the theme bundle {plain}");
            }
            AssetCheckKind::OverLimit => {}
        }
        let mut message = format!("The theme bundle file {path:?} was refused: {reason}.");
        if budgets != AssetDecodeBudgets::DEFAULT {
            message.push_str(&format!(
                " {} is held to tighter limits than SeedDesk's own themes.",
                capitalized(offered_by(trust))
            ));
        }
        message
    };
    let mut tracker = BundleBudgetTracker::new(budgets);
    for asset in &bundle.assets {
        let bytes = files
            .get(&asset.path)
            .ok_or_else(|| format!("The theme bundle file {:?} is missing.", asset.path))?;
        tracker
            .add_bundle_asset(asset.kind, bytes, seeddesk_scene::count_svg_path_commands)
            .map_err(|reason| refused(&asset.path, asset.kind.described(), reason))?;
        if bundle
            .background_image
            .as_ref()
            .is_some_and(|bg| bg.asset == asset.id)
        {
            validate_background_image_png(bytes, &budgets)
                .map_err(|reason| refused(&asset.path, asset.kind.described(), reason))?;
            seeddesk_core::icon::decode_png_rows(
                bytes,
                seeddesk_core::icon::PngLimits {
                    max_edge: budgets.max_image_dimension,
                    max_pixels: budgets.max_image_pixels,
                },
                |_, _, _, _| Ok(()),
            )
            .map_err(|error| {
                refused(
                    &asset.path,
                    asset.kind.described(),
                    AssetCheckError::new(error.to_string()),
                )
            })?;
        }
        if asset.kind == BundleAssetKind::Font {
            validate_bundle_font(bytes, &budgets)
                .map_err(|reason| refused(&asset.path, asset.kind.described(), reason))?;
        }
        if asset.kind == BundleAssetKind::Audio {
            if sounds.is_some_and(|s| s.references_sample_asset(&asset.id)) {
                validate_sample_audio_wav(bytes, &budgets)
                    .map_err(|reason| refused(&asset.path, asset.kind.described(), reason))?;
            } else if bytes.starts_with(b"RIFF") {
                validate_wav_audio(bytes, &budgets, budgets.max_audio_duration_ms)
                    .map_err(|reason| refused(&asset.path, asset.kind.described(), reason))?;
            }
        }
    }
    if let Some(module) = &bundle.wasm {
        let bytes = files
            .get(&module.path)
            .ok_or_else(|| format!("The theme bundle file {:?} is missing.", module.path))?;
        validate_wasm_header(bytes, &budgets)
            .map_err(|reason| refused(&module.path, "WebAssembly module", reason))?;
    }
    Ok(())
}

fn capitalized(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// Read and verify every declared file of a theme as it is `offered`. `read`
/// receives each declaration once and must refuse more than its `read_limit`
/// bytes before allocating them; [`check`] then holds it to its `limit`.
#[cfg(test)]
pub(crate) fn collect(
    bundle: &ThemeBundleSpec,
    offered: impl Into<Offered>,
    read: impl FnMut(&Declared) -> Result<Vec<u8>, SourceError>,
) -> Result<Files, SourceError> {
    collect_for_sounds(bundle, None, offered, read)
}

/// Like [`collect`], also enforcing `Sound::Sample` WAV duration and PCM
/// decoding bounds for any `BundleAssetKind::Audio` asset referenced by
/// `sounds`.
pub(crate) fn collect_for_sounds(
    bundle: &ThemeBundleSpec,
    sounds: Option<&Sounds>,
    offered: impl Into<Offered>,
    mut read: impl FnMut(&Declared) -> Result<Vec<u8>, SourceError>,
) -> Result<Files, SourceError> {
    let offered = offered.into();
    let trust = offered.trust;
    if let Err(reason) = check_trust(bundle, offered) {
        unapprovable(bundle, offered, &mut read)?;
        return Err(SourceError::Refused(reason));
    }
    check_asset_count(bundle, trust).map_err(SourceError::Refused)?;
    let limit = total_limit(&budgets_for_trust(trust));
    let mut files = Files::new();
    let mut total = 0_u64;
    for declared in declared(bundle, trust).map_err(SourceError::Refused)? {
        let bytes = read(&declared)?;
        check(&declared, &bytes).map_err(SourceError::Refused)?;
        total = total
            .checked_add(bytes.len() as u64)
            .filter(|total| *total <= limit)
            .ok_or_else(|| {
                SourceError::Refused(format!(
                    "The theme bundle's files together hold more than {}.",
                    size_text(limit)
                ))
            })?;
        files.insert(declared.path, bytes);
    }
    check_totals(bundle, trust, &files).map_err(SourceError::Refused)?;
    check_headers(bundle, sounds, trust, &files).map_err(SourceError::Refused)?;
    Ok(files)
}

/// Whether `files` is exactly the verified set the bundle of a theme offered
/// as `trust` describes declares, as a retained copy must be before it is
/// trusted again.
#[cfg(test)]
pub(crate) fn verify(
    bundle: &ThemeBundleSpec,
    offered: impl Into<Offered>,
    files: &Files,
) -> Result<(), String> {
    verify_for_sounds(bundle, None, offered, files)
}

/// Like [`verify`], also enforcing `Sound::Sample` WAV bounds for any
/// `BundleAssetKind::Audio` asset referenced by `sounds`.
pub(crate) fn verify_for_sounds(
    bundle: &ThemeBundleSpec,
    sounds: Option<&Sounds>,
    offered: impl Into<Offered>,
    files: &Files,
) -> Result<(), String> {
    let offered = offered.into();
    let trust = offered.trust;
    check_trust(bundle, offered)?;
    check_asset_count(bundle, trust)?;
    let declared = declared(bundle, trust)?;
    if declared.len() != files.len()
        || declared
            .iter()
            .any(|declared| !files.contains_key(&declared.path))
    {
        return Err("The retained theme bundle does not hold exactly the declared files.".into());
    }
    for declared in &declared {
        check(declared, &files[&declared.path])?;
    }
    check_totals(bundle, trust, files)?;
    check_headers(bundle, sounds, trust, files)
}

fn c_name(name: &std::ffi::OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

fn open_at(directory: &fs::File, name: &str, flags: libc::c_int) -> io::Result<fs::File> {
    let name = c_name(std::ffi::OsStr::new(name))?;
    // SAFETY: a valid directory descriptor and NUL-terminated name; the
    // returned descriptor is owned by the new File alone.
    let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}

/// Open the regular file at `relative` below `root` without following a
/// symbolic link in any component, without blocking on a FIFO, and only when
/// the opened file is the very one the name denotes.
pub(crate) fn open_beneath(root: &fs::File, relative: &str) -> io::Result<fs::File> {
    validate_relative_asset_path(relative).map_err(io::Error::other)?;
    let mut components = relative.split('/').collect::<Vec<_>>();
    let name = components.pop().expect("validated paths are not empty");
    let mut directory = root.try_clone()?;
    for component in components {
        directory = open_at(
            &directory,
            component,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )?;
    }
    let file = open_at(
        &directory,
        name,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
    )?;
    let opened = file.metadata()?;
    let mut named = std::mem::MaybeUninit::<libc::stat>::uninit();
    let c = c_name(std::ffi::OsStr::new(name))?;
    // SAFETY: valid descriptor, NUL-terminated name and writable stat buffer.
    if unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            c.as_ptr(),
            named.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatat succeeded and initialized the buffer.
    let named = unsafe { named.assume_init() };
    if !opened.is_file()
        || named.st_mode & libc::S_IFMT != libc::S_IFREG
        || opened.dev() != named.st_dev
        || opened.ino() != named.st_ino
    {
        return Err(io::Error::other(format!(
            "{relative:?} is not a regular file."
        )));
    }
    Ok(file)
}

pub(crate) fn read_bounded(file: fs::File, limit: u64) -> io::Result<Vec<u8>> {
    let length = file.metadata()?.len();
    if length > limit {
        return Err(io::Error::other(format!(
            "the file holds more than its limit of {limit} bytes."
        )));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(length).unwrap_or(0));
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other(format!(
            "the file holds more than its limit of {limit} bytes."
        )));
    }
    Ok(bytes)
}

fn open_directory(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

/// Whether a materialized bundle directory has its theme source, the cheap
/// presence test that decides whether an installation pass must look again.
pub(crate) fn is_present(target: &Path) -> bool {
    fs::symlink_metadata(target).is_ok_and(|metadata| metadata.is_dir())
        && fs::symlink_metadata(target.join(BUNDLE_MANIFEST_FILE))
            .is_ok_and(|metadata| metadata.is_file())
}

/// Whether `target` already holds exactly this theme source and every
/// declared file with its declared SHA-256, each within its limit for a
/// theme offered as `trust` describes.
pub(crate) fn matches(
    target: &Path,
    source: &[u8],
    bundle: &ThemeBundleSpec,
    trust: WasmTrustContext,
) -> bool {
    let Ok(declared) = declared(bundle, trust) else {
        return false;
    };
    let Ok(root) = open_directory(target) else {
        return false;
    };
    let same_source = open_beneath(&root, BUNDLE_MANIFEST_FILE)
        .and_then(|file| read_bounded(file, MAX_THEME_BYTES as u64))
        .is_ok_and(|bytes| bytes == source);
    same_source
        && declared.iter().all(|declared| {
            open_beneath(&root, &declared.path)
                .and_then(|file| read_bounded(file, declared.read_limit))
                .is_ok_and(|bytes| sha256_hex(&bytes) == declared.sha256)
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Materialized {
    Passes,
    /// Why it no longer passes, and whether that is the program it brings.
    Refused {
        reason: String,
        program: bool,
    },
    /// It cannot be read, which its presence checks repair.
    Unreadable,
}

/// Whether the bundle materialized at `target` still passes
/// [`verify_for_sounds`] for a theme offered as `trust` describes, as when its
/// repository's trust or SeedDesk's limits changed since it was accepted, also
/// validating `Sound::Sample`-referenced WAV clips under `sounds`.
pub(crate) fn check_materialized_for_sounds(
    target: &Path,
    bundle: &ThemeBundleSpec,
    sounds: Option<&Sounds>,
    offered: impl Into<Offered>,
) -> Materialized {
    let offered = offered.into();
    let refused = |reason| Materialized::Refused {
        reason,
        program: check_program(bundle, offered).is_err(),
    };
    let declared = match declared(bundle, offered.trust) {
        Ok(declared) => declared,
        Err(reason) => return refused(reason),
    };
    let Ok(root) = open_directory(target) else {
        return Materialized::Unreadable;
    };
    // Every file is opened before any is read, so a bundle missing one costs
    // no reading of the others.
    let mut opened = Vec::with_capacity(declared.len());
    for declared in &declared {
        match open_beneath(&root, &declared.path) {
            Ok(file)
                if file
                    .metadata()
                    .is_ok_and(|metadata| metadata.len() <= declared.read_limit) =>
            {
                opened.push((declared, file));
            }
            _ => return Materialized::Unreadable,
        }
    }
    let mut files = Files::new();
    for (declared, file) in opened {
        let Ok(bytes) = read_bounded(file, declared.read_limit) else {
            return Materialized::Unreadable;
        };
        files.insert(declared.path.clone(), bytes);
    }
    match verify_for_sounds(bundle, sounds, offered, &files) {
        Ok(()) => Materialized::Passes,
        Err(reason) => refused(reason),
    }
}

fn sync_directory(path: &Path) -> io::Result<()> {
    open_directory(path)?.sync_all()
}

fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Callers must hold the installation lock serializing materialization and collection under bundle
/// roots.
pub(crate) fn materialize(
    target: &Path,
    source: &[u8],
    bundle: &ThemeBundleSpec,
    trust: WasmTrustContext,
    files: &Files,
) -> io::Result<()> {
    if matches(target, source, bundle, trust) {
        return Ok(());
    }
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::other("a bundle directory has no parent"))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let staging = tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .tempdir_in(parent)?;
    fs::set_permissions(staging.path(), fs::Permissions::from_mode(0o700))?;
    let mut directories = BTreeSet::from([staging.path().to_owned()]);
    write_new(&staging.path().join(BUNDLE_MANIFEST_FILE), source)?;
    for (relative, bytes) in files {
        let path = staging.path().join(relative);
        let folder = path.parent().expect("a staged file has a parent");
        if directories.insert(folder.to_owned()) {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(folder)?;
            for ancestor in folder.ancestors() {
                if ancestor == staging.path() {
                    break;
                }
                directories.insert(ancestor.to_owned());
            }
        }
        write_new(&path, bytes)?;
    }
    for directory in directories.iter().rev() {
        sync_directory(directory)?;
    }
    let retired = match fs::symlink_metadata(target) {
        Ok(_) => {
            let retired = parent.join(format!("{RETIRED_PREFIX}{}", uuid::Uuid::new_v4()));
            fs::rename(target, &retired)?;
            Some(retired)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if let Err(error) = fs::rename(staging.path(), target) {
        if let Some(retired) = &retired {
            let _ = fs::rename(retired, target);
        }
        return Err(error);
    }
    let _ = staging.keep();
    sync_directory(parent)?;
    if let Some(retired) = retired {
        remove_entry(&retired)?;
    }
    Ok(())
}

fn remove_entry(path: &Path) -> io::Result<()> {
    let result = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) => Err(error),
    };
    match result {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn remove_if_empty(path: &Path) -> io::Result<()> {
    match fs::remove_dir(path) {
        Err(error)
            if !matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Err(error)
        }
        _ => Ok(()),
    }
}

fn real_directories(path: &Path) -> io::Result<Vec<(String, std::path::PathBuf)>> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut directories = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() && !name.starts_with('.') {
            directories.push((name, entry.path()));
        } else {
            // The installation lock guarantees no active staging/retirement directory exists, so
            // non-bundle entries can be removed.
            remove_entry(&entry.path())?;
        }
    }
    Ok(directories)
}

/// Callers must hold the installation lock.
pub(crate) fn retain_only(
    root: &Path,
    keep: &BTreeSet<(String, String, String)>,
) -> io::Result<()> {
    if !fs::symlink_metadata(root).is_ok_and(|metadata| metadata.is_dir()) {
        return remove_entry(root);
    }
    for (repository, repository_path) in real_directories(root)? {
        for (id, id_path) in real_directories(&repository_path)? {
            for (commit, commit_path) in real_directories(&id_path)? {
                if !keep.contains(&(repository.clone(), id.clone(), commit)) {
                    remove_entry(&commit_path)?;
                }
            }
            remove_if_empty(&id_path)?;
        }
        remove_if_empty(&repository_path)?;
    }
    Ok(())
}
