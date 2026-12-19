//! Resolves `file!()` via `const` evaluation to checkout-relative paths (`apps/<id>/...`,
//! `app-repositories/<name>/<id>/...` via `scripts/cargo.sh` link, or `crates/apps/<crate>/...`)
//! using `SEEDDESK_PACKAGE_DIRECTORY` and `SEEDDESK_SOURCE_DIRECTORY`
//! (`scripts/dependency_rustc.py`, `scripts/app_api.py`), handling `/seeddesk` remaps.
//! Never stores the build directory, keeping shared crates byte-identical across checkouts for the
//! compiler cache (`docs/agents/reference/COMPILER_CACHE.md`) and matching `[in_shared_crate]`
//! build identities (`docs/agents/reference/ASSET_REPOSITORIES.md`).

/// Where this crate stands in SeedDesk's tree: the one directory written down
/// here, and SeedDesk's own rather than an app's.
pub const CRATE_DIRECTORY: &str = "crates/apps/seeddesk-app-drawing";

/// Re-exported from `seeddesk-app-ui` so `[crate::widget::build_of]` and the app-test inventory
/// oracle share one canonical rule deciding whether a checkout-relative path belongs to a shared
/// crate vs. an app.
pub use seeddesk_app_ui::build_identity::{in_shared_crate, SHARED_CRATES_DIRECTORY};

/// This file as the compiler names it while it compiles this crate: the name
/// the build gives the checkout, then [`CRATE_DIRECTORY`] and [`THIS_FILE`].
const COMPILED_AS: &str = file!();

const THIS_FILE: &str = "src/source_location.rs";

/// What [`checkout_length`] answers for a build that names this crate's files
/// relative to it, as its own workspace would: no other file of such a build
/// is named by an absolute path below a checkout.
const UNNAMED: usize = usize::MAX;

/// How long the checkout's name is in `compiled`, what the compiler names the
/// file `file` of a crate standing at `directory` in the checkout, or
/// [`UNNAMED`] when the compiler names it relative to its crate.
const fn checkout_length(compiled: &str, directory: &str, file: &str) -> usize {
    let (compiled, directory, file) = (compiled.as_bytes(), directory.as_bytes(), file.as_bytes());
    if compiled.len() == file.len() && same(compiled, 0, file) {
        return UNNAMED;
    }
    let tail = directory.len() + 1 + file.len();
    if compiled.len() <= tail
        || compiled[0] != b'/'
        || compiled[compiled.len() - tail - 1] != b'/'
        || !same(compiled, compiled.len() - tail, directory)
        || compiled[compiled.len() - file.len() - 1] != b'/'
        || !same(compiled, compiled.len() - file.len(), file)
    {
        panic!(
            "seeddesk-app-toolkit must stand at crates/apps/seeddesk-app-drawing in its checkout"
        );
    }
    compiled.len() - tail - 1
}

const fn same(text: &[u8], at: usize, part: &[u8]) -> bool {
    if at + part.len() > text.len() {
        return false;
    }
    let mut index = 0;
    while index < part.len() {
        if text[at + index] != part[index] {
            return false;
        }
        index += 1;
    }
    true
}

/// Where `path` continues after this build's checkout name and separator,
/// when the compiler supplied a checkout name and the path lies below it.
const fn below_checkout(path: &[u8], compiled_as: &str) -> Option<usize> {
    let checkout = checkout_length(compiled_as, CRATE_DIRECTORY, THIS_FILE);
    let Some(after) = checkout.checked_add(1) else {
        return None;
    };
    if path.len() > after
        && same(path, 0, compiled_as.as_bytes().split_at(checkout).0)
        && path[checkout] == b'/'
    {
        Some(after)
    } else {
        None
    }
}

/// Validates SEEDDESK_PACKAGE_DIRECTORY is relative; panics if missing because the compositor
/// rejects host paths (rustdoc example collection skips calling this).
#[must_use]
pub const fn package(directory: Option<&str>) -> &str {
    let Some(directory) = directory else {
        panic!(
            "a Point at... location needs its package's directory below the checkout, which \
             the rustc wrapper scripts/cargo.sh compiles through names in \
             SEEDDESK_PACKAGE_DIRECTORY for every package of the checkout"
        );
    };
    let bytes = directory.as_bytes();
    let mut start = 0;
    let mut index = 0;
    while index <= bytes.len() {
        if index == bytes.len() || bytes[index] == b'/' {
            let length = index - start;
            if length == 0
                || (length == 1 && bytes[start] == b'.')
                || (length == 2 && bytes[start] == b'.' && bytes[start + 1] == b'.')
            {
                panic!(
                    "SEEDDESK_PACKAGE_DIRECTORY must name a package's directory below the checkout"
                );
            }
            start = index + 1;
        }
        index += 1;
    }
    directory
}

#[derive(Clone, Copy)]
struct Pieces<'a> {
    /// The directory to prepend; none when
    /// `file!()` already says the whole path below the checkout.
    directory: Option<&'a str>,
    /// Where the rest of the path starts in `file!()`.
    file: usize,
}

/// Computes the checkout-relative prefix (`package` or `source_directory`) and slice offset for
/// `file!()`: path dependencies already include the checkout path, so only workspace-relative files
/// and paths under a different checkout prefix prepend `package`.
const fn pieces<'a>(
    package: Option<&'a str>,
    source_directory: Option<&'a str>,
    file: &str,
    compiled_as: &str,
) -> Pieces<'a> {
    let bytes = file.as_bytes();
    if bytes.is_empty() {
        panic!("the compiler named no file for a Point at... location");
    }
    if bytes[0] != b'/' {
        // Cargo names workspace members' files relative to the workspace.
        // Older callers supply only the package, as standalone apps did.
        let directory = match source_directory {
            Some(directory) if directory.is_empty() => "", // The checkout root.
            Some(directory) => self::package(Some(directory)),
            None => self::package(package),
        };
        return Pieces {
            directory: Some(directory),
            file: 0,
        };
    }
    if let Some(after) = below_checkout(bytes, compiled_as) {
        // A path dependency: below the checkout, by this build's name for it.
        return Pieces {
            directory: None,
            file: after,
        };
    }
    // A file named below another name for the checkout than this crate's:
    // what follows the package's own directory.
    let directory = self::package(package);
    let package = directory.as_bytes();
    let mut at = bytes.len();
    while at > package.len() + 1 {
        at -= 1;
        let begin = at - package.len() - 1;
        if bytes[begin] == b'/' && bytes[at] == b'/' && same(bytes, begin + 1, package) {
            return Pieces {
                directory: Some(directory),
                file: at + 1,
            };
        }
    }
    panic!("a Point at... location lies in a file outside its own package");
}

#[must_use]
pub const fn path_length(package: Option<&str>, file: &str) -> usize {
    path_length_from(package, None, file)
}

/// Like [`path_length`], with the compiler's working directory below the checkout
/// for relative filenames. An empty directory names the checkout root.
#[must_use]
pub const fn path_length_from(
    package: Option<&str>,
    source_directory: Option<&str>,
    file: &str,
) -> usize {
    path_length_in(package, source_directory, file, COMPILED_AS)
}

const fn path_length_in(
    package: Option<&str>,
    source_directory: Option<&str>,
    file: &str,
    compiled_as: &str,
) -> usize {
    let pieces = pieces(package, source_directory, file, compiled_as);
    let rest = file.len() - pieces.file;
    match pieces.directory {
        Some(directory) if !directory.is_empty() => directory.len() + 1 + rest,
        _ => rest,
    }
}

/// The path below the checkout of `file`, a `file!()` taken in the crate whose
/// directory below the checkout is `package`, as `LENGTH` bytes:
/// [`path_length`]'s.
#[must_use]
pub const fn path<const LENGTH: usize>(package: Option<&str>, file: &str) -> [u8; LENGTH] {
    path_from(package, None, file)
}

/// Like [`path`], with the compiler's working directory below the checkout
/// for relative filenames; its length comes from [`path_length_from`].
#[must_use]
pub const fn path_from<const LENGTH: usize>(
    package: Option<&str>,
    source_directory: Option<&str>,
    file: &str,
) -> [u8; LENGTH] {
    let mut out = [0; LENGTH];
    if fill_in(&mut out, package, source_directory, file, COMPILED_AS) != LENGTH {
        panic!("a Point at... location's path is not as long as measured");
    }
    out
}

const fn fill_in(
    out: &mut [u8],
    package: Option<&str>,
    source_directory: Option<&str>,
    file: &str,
    compiled_as: &str,
) -> usize {
    let pieces = pieces(package, source_directory, file, compiled_as);
    let mut written = 0;
    if let Some(directory) = pieces.directory {
        if !directory.is_empty() {
            written = copy(out, written, directory.as_bytes(), 0);
            out[written] = b'/';
            written += 1;
        }
    }
    copy(out, written, file.as_bytes(), pieces.file)
}

/// `directory`, a `/`, and `file`, as `LENGTH` bytes: one file of a package
/// whose directory below the checkout is `directory`.
#[must_use]
pub const fn joined<const LENGTH: usize>(directory: &str, file: &str) -> [u8; LENGTH] {
    let mut out = [0; LENGTH];
    let mut written = copy(&mut out, 0, directory.as_bytes(), 0);
    out[written] = b'/';
    written = copy(&mut out, written + 1, file.as_bytes(), 0);
    if written != LENGTH {
        panic!("a package's file is not as long as measured");
    }
    out
}

const fn copy(out: &mut [u8], at: usize, from: &[u8], start: usize) -> usize {
    let mut index = start;
    let mut written = at;
    while index < from.len() {
        out[written] = from[index];
        written += 1;
        index += 1;
    }
    written
}

/// One of the paths above as text. Every cut falls next to a `/`, so the
/// bytes are always whole characters.
#[must_use]
pub const fn text(bytes: &'static [u8]) -> &'static str {
    match core::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => panic!("a Point at... location's path is not text"),
    }
}

/// Checkout-relative path of the call-site file (`apps/<id>/...`,
/// `app-repositories/<name>/<id>/...`, or `crates/apps/<crate>/...`).
/// Tests checking whether a location is this file must compare against this, never `file!()` (which
/// is package/workspace-relative).
#[macro_export]
macro_rules! this_file {
    () => {{
        const PACKAGE: Option<&str> = option_env!("SEEDDESK_PACKAGE_DIRECTORY");
        const SOURCE: Option<&str> = option_env!("SEEDDESK_SOURCE_DIRECTORY");
        const FILE: &str = file!();
        const BYTES: [u8; $crate::source_location::path_length_from(PACKAGE, SOURCE, FILE)] =
            $crate::source_location::path_from(PACKAGE, SOURCE, FILE);
        const PATH: &str = $crate::source_location::text(&BYTES);
        PATH
    }};
}

/// Checkout-relative directory of the call-site package without a trailing `/` (`apps/<id>`,
/// `app-repositories/<name>/<id>`, or `crates/apps/<crate>`), supplied by the rustc wrapper via
/// `SEEDDESK_PACKAGE_DIRECTORY` (`[package]`).
#[macro_export]
macro_rules! this_package {
    () => {{
        const PACKAGE: &str =
            $crate::source_location::package(option_env!("SEEDDESK_PACKAGE_DIRECTORY"));
        PACKAGE
    }};
}

/// Checkout-relative path of `$file` inside the call-site package (`package_file!("")` yields the
/// directory with a trailing `/`).
/// App tests must name their files with this so tests hold whether the app lives in SeedDesk or an
/// asset repository.
#[macro_export]
macro_rules! package_file {
    ($file:literal) => {{
        const PACKAGE: &str = $crate::this_package!();
        const FILE: &str = $file;
        const BYTES: [u8; PACKAGE.len() + 1 + FILE.len()] =
            $crate::source_location::joined(PACKAGE, FILE);
        const PATH: &str = $crate::source_location::text(&BYTES);
        PATH
    }};
}

#[cfg(test)]
mod tests {
    use super::{
        below_checkout, checkout_length, fill_in, in_shared_crate, package, path_length,
        path_length_in, text, COMPILED_AS, CRATE_DIRECTORY, THIS_FILE, UNNAMED,
    };

    const NAMED: &str = "/build/seeddesk/crates/apps/seeddesk-app-drawing/src/source_location.rs";

    fn checkout() -> &'static str {
        NAMED
            .split_at(checkout_length(NAMED, CRATE_DIRECTORY, THIS_FILE))
            .0
    }

    fn path_of(package: &str, file: &str) -> String {
        path_of_in(package, file, NAMED)
    }

    fn path_of_in(package: &str, file: &str, compiled_as: &str) -> String {
        path_from_in(package, None, file, compiled_as)
    }

    fn path_from_in(package: &str, source: Option<&str>, file: &str, compiled_as: &str) -> String {
        let mut bytes = vec![0; path_length_in(Some(package), source, file, compiled_as)];
        assert_eq!(
            fill_in(&mut bytes, Some(package), source, file, compiled_as),
            bytes.len()
        );
        String::from_utf8(bytes).expect("text")
    }

    #[test]
    fn this_crate_finds_the_checkout_from_its_own_files_name() {
        let checkout = checkout_length(COMPILED_AS, CRATE_DIRECTORY, THIS_FILE);
        if checkout == UNNAMED {
            assert_eq!(COMPILED_AS, THIS_FILE);
        } else {
            assert_eq!(
                format!(
                    "{}/{CRATE_DIRECTORY}/{THIS_FILE}",
                    COMPILED_AS.split_at(checkout).0
                ),
                COMPILED_AS
            );
        }
        assert_eq!(
            checkout_length(
                "/build/seeddesk/crates/apps/seeddesk-app-drawing/src/source_location.rs",
                CRATE_DIRECTORY,
                THIS_FILE
            ),
            "/build/seeddesk".len()
        );
        assert_eq!(
            checkout_length(
                "/seeddesk/crates/apps/seeddesk-app-drawing/src/source_location.rs",
                CRATE_DIRECTORY,
                THIS_FILE
            ),
            "/seeddesk".len(),
            "the name a remapping build gives every checkout"
        );
        assert_eq!(
            checkout_length(
                "/crates/apps/seeddesk-app-drawing/src/source_location.rs",
                CRATE_DIRECTORY,
                THIS_FILE
            ),
            0,
            "a checkout at the root of the file system"
        );
        assert_eq!(
            checkout_length(THIS_FILE, CRATE_DIRECTORY, THIS_FILE),
            UNNAMED,
            "a build of this crate as its own workspace"
        );
        assert_eq!(below_checkout(NAMED.as_bytes(), THIS_FILE), None);
        assert_eq!(
            below_checkout(NAMED.as_bytes(), NAMED),
            Some("/build/seeddesk/".len())
        );
    }

    #[test]
    #[should_panic(expected = "must stand at crates/apps/seeddesk-app-drawing")]
    fn this_crate_anywhere_else_in_a_tree_stops_the_build() {
        let _ = checkout_length(
            "/build/seeddesk/vendor/seeddesk-app-toolkit/src/source_location.rs",
            CRATE_DIRECTORY,
            THIS_FILE,
        );
    }

    #[test]
    fn an_apps_own_file_is_named_inside_its_directory_below_the_checkout() {
        for compiled_as in [NAMED, THIS_FILE] {
            assert_eq!(
                path_of_in("apps/calculator", "src/paint.rs", compiled_as),
                "apps/calculator/src/paint.rs"
            );
        }
    }

    #[test]
    fn a_workspace_members_relative_file_is_named_from_the_workspace() {
        for compiled_as in [NAMED, THIS_FILE] {
            assert_eq!(
                path_from_in(
                    "apps/settings/crates/input",
                    Some("apps/settings"),
                    "crates/input/src/mouse/paint.rs",
                    compiled_as,
                ),
                "apps/settings/crates/input/src/mouse/paint.rs",
            );
            assert_eq!(
                path_from_in(
                    "crates/seeddesk-ui",
                    Some(""),
                    "crates/seeddesk-ui/src/lib.rs",
                    compiled_as,
                ),
                "crates/seeddesk-ui/src/lib.rs",
            );
            assert_eq!(
                path_from_in(
                    "app-repositories/garden/fixture-app/crates/view",
                    Some("app-repositories/garden/fixture-app"),
                    "crates/view/src/paint.rs",
                    compiled_as,
                ),
                "app-repositories/garden/fixture-app/crates/view/src/paint.rs",
            );
        }
        // An absolute filename still carries its own origin, even when the
        // compiler runs in a different workspace.
        assert_eq!(
            path_from_in(
                "apps/settings/crates/input",
                Some("apps/settings"),
                "/elsewhere/tree/apps/settings/crates/input/src/mouse/paint.rs",
                NAMED,
            ),
            "apps/settings/crates/input/src/mouse/paint.rs",
        );
    }

    /// Tests that `scripts/cargo.sh`'s symlink at `app-repositories/<name>` preserves the
    /// repository's prefix in the checkout-relative path so it matches the repository's build
    /// identity.
    #[test]
    fn a_repository_apps_file_is_named_through_the_repositorys_link() {
        assert_eq!(
            path_of("app-repositories/garden/fixture-app", "src/paint.rs"),
            "app-repositories/garden/fixture-app/src/paint.rs"
        );
    }

    #[test]
    fn a_path_dependencys_absolute_file_is_named_below_the_checkout() {
        let file = format!(
            "{}/crates/apps/seeddesk-control-ui/src/paint.rs",
            checkout()
        );
        assert_eq!(
            path_of("crates/apps/seeddesk-control-ui", &file),
            "crates/apps/seeddesk-control-ui/src/paint.rs"
        );
        // A file of another crate it reaches is named where it really is.
        let elsewhere = format!("{}/crates/seeddesk-stall-client/src/lib.rs", checkout());
        assert_eq!(
            path_of("crates/apps/seeddesk-control-ui", &elsewhere),
            "crates/seeddesk-stall-client/src/lib.rs"
        );
    }

    #[test]
    fn a_file_named_below_another_checkout_name_is_named_after_its_own_package() {
        for compiled_as in [NAMED, THIS_FILE] {
            assert_eq!(
                path_of_in(
                    "crates/apps/seeddesk-control-ui",
                    "/elsewhere/a-checkout/crates/apps/seeddesk-control-ui/src/form.rs",
                    compiled_as
                ),
                "crates/apps/seeddesk-control-ui/src/form.rs"
            );
        }
    }

    /// What every location is worked out of is the same in every checkout,
    /// so a crate stamping locations compiles to the same bytes in each.
    #[test]
    fn a_package_directory_is_a_relative_one_below_the_checkout() {
        for directory in [
            "apps/calculator",
            "app-repositories/garden/fixture-app",
            CRATE_DIRECTORY,
        ] {
            assert_eq!(package(Some(directory)), directory);
        }
    }

    /// A shared crate's file is named below the checkout already, so it asks
    /// for no package directory, which `rustdoc` compiles its examples
    /// without.
    #[test]
    fn a_path_dependencys_file_needs_no_package_directory() {
        let file = format!(
            "{}/crates/apps/seeddesk-control-ui/src/paint.rs",
            checkout()
        );
        let mut bytes = vec![0; path_length_in(None, None, &file, NAMED)];
        assert_eq!(fill_in(&mut bytes, None, None, &file, NAMED), bytes.len());
        assert_eq!(bytes, b"crates/apps/seeddesk-control-ui/src/paint.rs");
    }

    #[test]
    #[should_panic(expected = "SEEDDESK_PACKAGE_DIRECTORY for every package")]
    fn an_apps_own_file_without_a_package_directory_stops_the_build() {
        let _ = path_length(None, "src/paint.rs");
    }

    #[test]
    fn the_macros_name_this_file_and_this_crate() {
        assert_eq!(
            crate::this_file!(),
            "crates/apps/seeddesk-app-drawing/src/source_location.rs"
        );
        assert_eq!(crate::this_package!(), CRATE_DIRECTORY);
        assert_eq!(
            crate::package_file!("src/source_location.rs"),
            crate::this_file!()
        );
        assert_eq!(
            crate::package_file!(""),
            "crates/apps/seeddesk-app-drawing/"
        );
        assert_eq!(text(b"apps/calculator"), "apps/calculator");
    }

    /// SeedDesk's crates are told apart from every app by where they stand,
    /// never by a name: a repository's app with a `crates` directory of its
    /// own is still the app's.
    #[test]
    fn only_a_location_below_seeddesks_crates_is_a_shared_one() {
        for shared in [
            "crates/apps/seeddesk-app-drawing/src/controls.rs",
            "crates/apps/seeddesk-control-ui/src/paint.rs",
            "crates/seeddesk-stall-client/src/lib.rs",
            crate::this_file!(),
        ] {
            assert!(in_shared_crate(shared), "{shared}");
        }
        for own in [
            "apps/calculator/src/paint.rs",
            "app-repositories/garden/fixture-app/src/paint.rs",
            "app-repositories/crates/fixture-app/src/paint.rs",
            "apps/crates/src/main.rs",
            "crates",
            "crates/",
            "cratesish/src/main.rs",
        ] {
            assert!(!in_shared_crate(own), "{own}");
        }
    }

    #[test]
    #[should_panic(expected = "below the checkout")]
    fn an_absolute_package_directory_has_no_name_in_the_checkout() {
        let _ = package(Some("/somewhere/else/fixture-app"));
    }

    #[test]
    #[should_panic(expected = "below the checkout")]
    fn a_package_directory_climbing_out_of_the_checkout_has_no_name_in_it() {
        let _ = package(Some("apps/../../fixture-app"));
    }

    #[test]
    #[should_panic(expected = "below the checkout")]
    fn an_empty_package_directory_is_none() {
        let _ = package(Some(""));
    }

    #[test]
    #[should_panic(expected = "outside its own package")]
    fn an_absolute_file_outside_the_checkout_and_its_package_has_no_name() {
        let _ = path_length(
            Some("crates/apps/seeddesk-control-ui"),
            "/somewhere/else/src/paint.rs",
        );
    }
}
