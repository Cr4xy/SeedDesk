//! Writes the list of built-in themes from what `themes/` holds, so adding a theme there ships it.
//!
//! A theme is `themes/<name>.json` or the package `themes/<name>/theme.json`. `original`, the
//! fallback every build needs, comes first; the others follow by name. The list holds each file's
//! text rather than its path, so one compilation serves every checkout.
//!
//! What a preview leaves standing is read from this declaration:
// seeddesk-build-inputs-dir: themes

use std::{env, fmt::Write as _, fs, path::Path};

// Shared with `seeddesk_appearance::appearance::theme::shipped_discovery`.
#[allow(dead_code)]
#[path = "src/appearance/theme/shipped_discovery.rs"]
mod shipped_discovery;

/// Writes `bytes` to `dest` inside `OUT_DIR`, skipping unchanged writes to keep mtime intact.
fn write_out_if_changed(dest: &Path, bytes: &[u8]) {
    if fs::read(dest).ok().as_deref() == Some(bytes) {
        return;
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .unwrap_or_else(|error| panic!("create {}: {error}", parent.display()));
    }
    // atomic-write: exempt OUT_DIR is private to this build.
    #[allow(clippy::disallowed_methods)]
    fs::write(dest, bytes).unwrap_or_else(|error| panic!("write {}: {error}", dest.display()));
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/appearance/theme/shipped_discovery.rs");

    let discovered = shipped_discovery::scan_themes_dir(Path::new("themes"))
        .unwrap_or_else(|error| panic!("{error}"));
    for path in &discovered.rerun_paths {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    let mut list = String::from(
        "/// Every theme SeedDesk ships, Original first and the others by name, carried in every app\n\
         /// so standalone apps still draw them. [`carried`] returns this list everywhere except\n\
         /// style-gallery draft fixtures; tests enforce format, name, and readability.\n\
         pub const SHIPPED: &[Shipped] = &[\n",
    );
    for theme in &discovered.themes {
        let _ = writeln!(
            list,
            "    Shipped {{ name: {:?}, file: {:?} }},",
            theme.name, theme.text
        );
    }
    list += "];\n\n";

    let out_dir = env::var_os("OUT_DIR").expect("Cargo names OUT_DIR for a build script");
    let out_dir = Path::new(&out_dir);
    let sidecar_root = out_dir.join("shipped_bundle_files");

    list +=
        "/// Sidecar files auto-discovered inside packaged theme directories (`themes/<name>/`).\n";
    list += "pub const SHIPPED_BUNDLE_FILES: &[(&str, ShippedBundleFiles)] = &[\n";
    for (theme_name, files) in &discovered.bundle_files {
        let _ = writeln!(list, "    ({theme_name:?}, &[");
        for (rel_path, bytes) in files {
            let dest = sidecar_root.join(theme_name).join(rel_path);
            write_out_if_changed(&dest, bytes);
            let out_rel = format!("/shipped_bundle_files/{theme_name}/{rel_path}");
            let _ = writeln!(
                list,
                "        ({rel_path:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), {out_rel:?}))),"
            );
        }
        list.push_str("    ]),\n");
    }
    list += "];\n";

    let out = out_dir.join("shipped_themes.rs");
    // An unchanged list is left as it stands, its time with it.
    write_out_if_changed(&out, list.as_bytes());
}
