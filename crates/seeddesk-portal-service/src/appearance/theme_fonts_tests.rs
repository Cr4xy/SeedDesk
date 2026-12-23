use super::*;
use seeddesk_ui::appearance::theme::{Faces, Published, ThemeName};
use seeddesk_ui::appearance::{Accent, InterfaceFont, MonospaceFont};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
};

fn naming(faces: Faces) -> Theme {
    let mut theme = Theme::original();
    theme.name = "faced".to_owned();
    theme.label = "Faced".to_owned();
    theme.typography.faces = faces;
    theme
}

fn science_fiction() -> Faces {
    Faces {
        interface: Face::Cabin,
        heading: Face::Orbitron,
        display: Face::Orbitron,
        monospace: Face::JetbrainsMono,
    }
}

fn chosen(theme: Theme, interface: InterfaceFont, monospace: MonospaceFont) -> Snapshot {
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = ThemeName::new(&theme.name).expect("a theme's name");
    snapshot.preferences.interface_font = interface;
    snapshot.preferences.monospace_font = monospace;
    snapshot.theme = Some(Arc::new(Published {
        accent: Accent::ORIGINAL,
        theme,
    }));
    snapshot
}

#[test]
fn a_theme_s_faces_are_installed_whole_and_a_theme_naming_none_installs_nothing() {
    let home = tempfile::tempdir().unwrap();
    let root = directory(home.path());
    assert!(root.ends_with(".local/share/fonts"));
    assert_eq!(install(home.path(), &Theme::original()).unwrap(), None);
    assert!(!root.exists(), "Original writes nothing");
    assert_eq!(installed_for(&Theme::original(), Some(home.path())), None);

    let theme = naming(science_fiction());
    assert_eq!(installed_for(&theme, Some(home.path())), None);
    let name = install(home.path(), &theme)
        .unwrap()
        .expect("faces to install");
    let installed = root.join(&name);
    assert!(KIND.ours(&installed));
    assert_eq!(installed_for(&theme, Some(home.path())), Some(name.clone()));
    let mut files = fs::read_dir(&installed)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(
        files,
        [
            "Cabin.ttf",
            "JetBrainsMono.ttf",
            "LICENSE-Cabin.txt",
            "LICENSE-JetBrainsMono.txt",
            "LICENSE-Orbitron.txt",
            "Orbitron.ttf",
            MARKER_FILE,
        ],
        "each face once, with its license"
    );
    assert_eq!(
        fs::read(installed.join("Orbitron.ttf")).unwrap(),
        Face::Orbitron.proportional_bytes().unwrap(),
        "the very bytes SeedDesk draws with"
    );
    assert_eq!(
        fs::metadata(&installed).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let inode = fs::metadata(installed.join("Cabin.ttf")).unwrap().ino();
    assert_eq!(install(home.path(), &theme).unwrap(), Some(name.clone()));
    assert_eq!(
        fs::metadata(installed.join("Cabin.ttf")).unwrap().ino(),
        inode,
        "faces already in place are not written again"
    );

    let own = root.join("Personal");
    fs::create_dir(&own).unwrap();
    seeddesk_atomic_file::write(own.join("Mine.ttf"), "a person's own face").unwrap();
    let lookalike = root.join("SeedDesk-0123456789abcdef");
    fs::create_dir(&lookalike).unwrap();
    seeddesk_atomic_file::write(lookalike.join(MARKER_FILE), "not ours").unwrap();

    let display_only = naming(Faces {
        display: Face::Orbitron,
        ..Faces::ORIGINAL
    });
    let next = install(home.path(), &display_only)
        .unwrap()
        .expect("Orbitron");
    assert_ne!(next, name);
    assert!(!installed.exists(), "the earlier theme's faces are retired");
    assert_eq!(installed_for(&theme, Some(home.path())), None);
    assert!(own.exists() && lookalike.exists());

    fs::remove_file(root.join(&next).join("Orbitron.ttf")).unwrap();
    assert_eq!(installed_for(&display_only, Some(home.path())), None);
    assert_eq!(
        install(home.path(), &display_only).unwrap(),
        Some(next.clone())
    );
    assert!(root.join(&next).join("Orbitron.ttf").is_file());

    assert_eq!(install(home.path(), &Theme::original()).unwrap(), None);
    assert!(!root.join(&next).exists(), "Original retires what is left");
    assert!(own.exists() && lookalike.exists());
}

#[test]
fn the_serial_changes_with_every_installation_and_is_zero_without_one() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(serial(None), 0);
    let first = install(home.path(), &naming(science_fiction()))
        .unwrap()
        .unwrap();
    let second = install(
        home.path(),
        &naming(Faces {
            heading: Face::SpaceGrotesk,
            ..science_fiction()
        }),
    )
    .unwrap()
    .unwrap();
    assert!(serial(Some(&first)) > 0);
    assert!(serial(Some(&second)) > 0);
    assert_ne!(serial(Some(&first)), serial(Some(&second)));
    assert_eq!(serial(Some("Personal")), 0);
}

#[test]
fn toolkits_are_told_a_theme_s_family_only_once_it_is_installed() {
    let theme = naming(science_fiction());
    let kept = chosen(
        theme.clone(),
        InterfaceFont::Original,
        MonospaceFont::Regular,
    );
    assert_eq!(interface_font_name(&kept, false), "Sans");
    assert_eq!(monospace_font_name(&kept, false), "DejaVu Sans Mono");
    assert_eq!(interface_font_name(&kept, true), "Cabin");
    assert_eq!(monospace_font_name(&kept, true), "JetBrains Mono");

    let picked = chosen(theme, InterfaceFont::Serif, MonospaceFont::Bold);
    for installed in [false, true] {
        assert_eq!(interface_font_name(&picked, installed), "DejaVu Serif");
        assert_eq!(
            monospace_font_name(&picked, installed),
            "DejaVu Sans Mono Bold"
        );
    }

    for installed in [false, true] {
        assert_eq!(interface_font_name(&Snapshot::default(), installed), "Sans");
        assert_eq!(
            monospace_font_name(&Snapshot::default(), installed),
            "DejaVu Sans Mono"
        );
    }
}

#[test]
fn a_stale_or_failed_installation_never_names_faces_that_are_not_in_place() {
    let theme = Arc::new(naming(science_fiction()));
    let key = staging_key(&theme, None);
    let original_key = staging_key(&Theme::original(), None);
    let (send, result) = mpsc::channel();
    let mut publication = Publication {
        job: Some(Job {
            key: key.clone(),
            result,
        }),
        ..Publication::default()
    };
    publication.complete();
    assert_eq!(publication.installed(&key), None, "still being written");
    send.send(Ok(Some("SeedDesk-0123456789abcdef".into())))
        .unwrap();
    publication.complete();
    assert_eq!(
        publication.installed(&key),
        Some("SeedDesk-0123456789abcdef")
    );
    assert_eq!(
        publication.installed(&original_key),
        None,
        "an old completion names nothing under a new choice"
    );
    let (send, result) = mpsc::channel();
    publication.job = Some(Job {
        key: key.clone(),
        result,
    });
    send.send(Err(io::Error::from(io::ErrorKind::PermissionDenied)))
        .unwrap();
    publication.complete();
    assert_eq!(publication.installed(&key), None);

    let home = tempfile::tempdir().unwrap();
    let wanted = generated(&theme, Some(home.path())).unwrap();
    let occupied = directory(home.path()).join(&wanted.name);
    fs::create_dir_all(&occupied).unwrap();
    seeddesk_atomic_file::write(occupied.join("Mine.ttf"), "a person's own").unwrap();
    assert_eq!(
        install(home.path(), &theme).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(installed_for(&theme, Some(home.path())), None);
    assert_eq!(
        fs::read_to_string(occupied.join("Mine.ttf")).unwrap(),
        "a person's own"
    );
}

fn rebrand_ttf_ascii(bytes: &[u8], from: &str, to: &str) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let mut out = bytes.to_vec();
    let from_ascii = from.as_bytes();
    let to_ascii = to.as_bytes();
    let from_utf16: Vec<u8> = from.bytes().flat_map(|b| [0, b]).collect();
    let to_utf16: Vec<u8> = to.bytes().flat_map(|b| [0, b]).collect();
    for i in 0..=out.len().saturating_sub(from_utf16.len()) {
        if &out[i..i + from_utf16.len()] == from_utf16.as_slice() {
            out[i..i + from_utf16.len()].copy_from_slice(&to_utf16);
        }
    }
    for i in 0..=out.len().saturating_sub(from_ascii.len()) {
        if &out[i..i + from_ascii.len()] == from_ascii {
            out[i..i + from_ascii.len()].copy_from_slice(to_ascii);
        }
    }
    out
}

#[test]
fn bundled_theme_fonts_stage_atomically_advertise_safe_families_and_retire_on_fallback() {
    use seeddesk_ui::appearance::theme::bundle::{
        BundleAsset, BundleAssetKind, BundleFonts, ThemeBundleSpec, BUNDLE_SCHEMA,
    };
    use seeddesk_ui::appearance::theme::bundle_assets;
    use seeddesk_ui::text_layout::fonts;

    let home = tempfile::tempdir().unwrap();
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let ui_bytes = rebrand_ttf_ascii(fonts::orbitron_bytes(), "Orbitron", "CustomUI");
    let mono_bytes = rebrand_ttf_ascii(
        fonts::jetbrains_mono_bytes(),
        "JetBrains Mono",
        "CustomMonoFont",
    );
    let ui_sha = bundle_assets::sha256_hex(&ui_bytes);
    let mono_sha = bundle_assets::sha256_hex(&mono_bytes);

    let bundle_root = repository::bundle_dir(home.path(), "demo", "staged", commit);
    fs::create_dir_all(bundle_root.join("assets/nested")).unwrap();
    seeddesk_atomic_file::write(bundle_root.join("assets/nested/ui.ttf"), &ui_bytes).unwrap();
    seeddesk_atomic_file::write(bundle_root.join("assets/nested/mono.ttf"), &mono_bytes).unwrap();

    let reference = repository::reference("demo", "staged").unwrap();
    let mut theme = Theme::original();
    theme.name = reference.clone();
    theme.label = "Staged".into();
    theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![
            BundleAsset {
                id: "ui-face".into(),
                kind: BundleAssetKind::Font,
                path: "assets/nested/ui.ttf".into(),
                sha256: ui_sha.clone(),
                max_bytes: ui_bytes.len() as u64,
            },
            BundleAsset {
                id: "mono-face".into(),
                kind: BundleAssetKind::Font,
                path: "assets/nested/mono.ttf".into(),
                sha256: mono_sha.clone(),
                max_bytes: mono_bytes.len() as u64,
            },
        ],
        materials: Vec::new(),
        wasm: None,
        accent: None,
        background_image: None,
        fonts: BundleFonts {
            interface: Some("ui-face".into()),
            heading: None,
            display: None,
            monospace: Some("mono-face".into()),
        },
    });

    let previous_available = repository::available();
    let mut next_available = (*previous_available).clone();
    next_available.themes.push(repository::AvailableTheme {
        reference: reference.clone(),
        repository: Some("demo".into()),
        commit: Some(commit.into()),
        preview_owner: None,
        request: None,
        theme: Arc::new(theme.clone()),
    });
    repository::adopt_available(Arc::new(next_available));

    // Install writes sanitized flat filenames atomically under SeedDesk-<digest>/.
    let installed_name = install(home.path(), &theme)
        .unwrap()
        .expect("bundled theme fonts installed");
    let installed_dir = directory(home.path()).join(&installed_name);
    assert!(KIND.ours(&installed_dir));
    assert_eq!(
        installed_for(&theme, Some(home.path())),
        Some(installed_name.clone())
    );
    let expected_ui = format!("bundle-ui-face-{}.ttf", &ui_sha[..12]);
    let expected_mono = format!("bundle-mono-face-{}.ttf", &mono_sha[..12]);
    let mut staged_files: Vec<String> = fs::read_dir(&installed_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    staged_files.sort();
    assert_eq!(
        staged_files,
        vec![MARKER_FILE, &expected_mono, &expected_ui]
    );
    assert_eq!(
        fs::read(installed_dir.join(&expected_ui)).unwrap(),
        ui_bytes
    );
    assert_eq!(
        fs::read(installed_dir.join(&expected_mono)).unwrap(),
        mono_bytes
    );

    // Portal family-name queries advertise extracted family names only once installed,
    // respect user overrides, and fall back on TrustedSurface.
    let snap = chosen(
        theme.clone(),
        InterfaceFont::Original,
        MonospaceFont::Regular,
    );
    assert_eq!(
        interface_font_name_with_home(&snap, false, Some(home.path())),
        "Sans"
    );
    assert_eq!(
        monospace_font_name_with_home(&snap, false, Some(home.path())),
        "DejaVu Sans Mono"
    );
    assert_eq!(
        interface_font_name_with_home(&snap, true, Some(home.path())),
        "CustomUI"
    );
    assert_eq!(
        monospace_font_name_with_home(&snap, true, Some(home.path())),
        "CustomMonoFont"
    );
    {
        let _trusted = TrustedSurface::enter();
        assert_eq!(
            interface_font_name_with_home(&snap, true, Some(home.path())),
            "Sans"
        );
    }

    // N2: Repeated portal queries hit the bounded metadata cache without
    // re-reading or re-hashing the source bundle files on disk.
    fs::remove_file(bundle_root.join("assets/nested/ui.ttf")).unwrap();
    assert_eq!(
        installed_for(&theme, Some(home.path())),
        Some(installed_name.clone())
    );
    assert_eq!(
        interface_font_name_with_home(&snap, true, Some(home.path())),
        "CustomUI"
    );
    seeddesk_atomic_file::write(bundle_root.join("assets/nested/ui.ttf"), &ui_bytes).unwrap();

    // M2: A font-only update on the SAME published theme (where `bundle: None`
    // leaves theme.json identical) produces a distinct StagingKey and invalidates
    // the previous Publication entry so theme_fonts restages.
    let published_without_bundle = Theme {
        bundle: None,
        ..theme.clone()
    };
    let key_v1 = staging_key(&published_without_bundle, Some(home.path()));
    let mut pub_state = Publication {
        key: Some(key_v1.clone()),
        installed: Some(installed_name.clone()),
        job: None,
    };
    assert_eq!(pub_state.installed(&key_v1), Some(installed_name.as_str()));

    let ui_v2 = rebrand_ttf_ascii(fonts::orbitron_bytes(), "Orbitron", "CustomV2");
    let ui_v2_sha = bundle_assets::sha256_hex(&ui_v2);
    let commit_v2 = "fedcba9876543210fedcba9876543210fedcba98";
    let bundle_v2 = repository::bundle_dir(home.path(), "demo", "staged", commit_v2);
    fs::create_dir_all(bundle_v2.join("assets/nested")).unwrap();
    seeddesk_atomic_file::write(bundle_v2.join("assets/nested/ui.ttf"), &ui_v2).unwrap();
    seeddesk_atomic_file::write(bundle_v2.join("assets/nested/mono.ttf"), &mono_bytes).unwrap();
    let mut theme_v2 = theme.clone();
    theme_v2.bundle.as_mut().unwrap().assets[0].sha256 = ui_v2_sha;
    theme_v2.bundle.as_mut().unwrap().assets[0].max_bytes = ui_v2.len() as u64;
    let mut avail_v2 = (*previous_available).clone();
    avail_v2.themes.push(repository::AvailableTheme {
        reference: reference.clone(),
        repository: Some("demo".into()),
        commit: Some(commit_v2.into()),
        preview_owner: None,
        request: None,
        theme: Arc::new(theme_v2),
    });
    repository::adopt_available(Arc::new(avail_v2));
    let key_v2 = staging_key(&published_without_bundle, Some(home.path()));
    assert_ne!(key_v1, key_v2);
    assert_eq!(pub_state.installed(&key_v2), None);
    let installed_v2 = install(home.path(), &published_without_bundle)
        .unwrap()
        .expect("updated bundled font restages");
    assert_ne!(installed_v2, installed_name);
    pub_state.key = Some(key_v2.clone());
    pub_state.installed = Some(installed_v2.clone());
    assert_eq!(pub_state.installed(&key_v2), Some(installed_v2.as_str()));

    // Restore v1 catalogue for remaining checks.
    let mut avail_v1 = (*previous_available).clone();
    avail_v1.themes.push(repository::AvailableTheme {
        reference: reference.clone(),
        repository: Some("demo".into()),
        commit: Some(commit.into()),
        preview_owner: None,
        request: None,
        theme: Arc::new(theme.clone()),
    });
    repository::adopt_available(Arc::new(avail_v1));
    let _ = install(home.path(), &theme).unwrap();

    // N3: A bundled font claiming a reserved built-in family name ("Orbitron")
    // is refused by fontconfig staging and never shadows built-in families.
    let spoof_bytes = fonts::orbitron_bytes();
    let spoof_sha = bundle_assets::sha256_hex(spoof_bytes);
    let spoof_dir = repository::bundle_dir(home.path(), "demo", "spoof", commit);
    fs::create_dir_all(spoof_dir.join("assets")).unwrap();
    seeddesk_atomic_file::write(spoof_dir.join("assets/spoof.ttf"), spoof_bytes).unwrap();
    let spoof_ref = repository::reference("demo", "spoof").unwrap();
    let mut spoof_theme = Theme::original();
    spoof_theme.name = spoof_ref.clone();
    spoof_theme.label = "Spoof".into();
    spoof_theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![BundleAsset {
            id: "spoof".into(),
            kind: BundleAssetKind::Font,
            path: "assets/spoof.ttf".into(),
            sha256: spoof_sha,
            max_bytes: spoof_bytes.len() as u64,
        }],
        materials: Vec::new(),
        wasm: None,
        accent: None,
        background_image: None,
        fonts: BundleFonts {
            interface: Some("spoof".into()),
            heading: None,
            display: None,
            monospace: None,
        },
    });
    let mut spoof_avail = (*repository::available()).clone();
    spoof_avail.themes.push(repository::AvailableTheme {
        reference: spoof_ref,
        repository: Some("demo".into()),
        commit: Some(commit.into()),
        preview_owner: None,
        request: None,
        theme: Arc::new(spoof_theme.clone()),
    });
    repository::adopt_available(Arc::new(spoof_avail));
    assert_eq!(install(home.path(), &spoof_theme).unwrap(), None);
    let spoof_snap = chosen(spoof_theme, InterfaceFont::Original, MonospaceFont::Regular);
    assert_eq!(
        interface_font_name_with_home(&spoof_snap, true, Some(home.path())),
        "Sans"
    );
    let overridden = chosen(theme.clone(), InterfaceFont::Serif, MonospaceFont::Bold);
    assert_eq!(
        interface_font_name_with_home(&overridden, true, Some(home.path())),
        "DejaVu Serif"
    );
    assert_eq!(
        monospace_font_name_with_home(&overridden, true, Some(home.path())),
        "DejaVu Sans Mono Bold"
    );

    // Switching to Original retires the bundled font staging directory cleanly.
    assert_eq!(install(home.path(), &Theme::original()).unwrap(), None);
    assert!(!installed_dir.exists());

    // Tampered font file (SHA-256 mismatch) stages nothing and falls back cleanly.
    seeddesk_atomic_file::write(bundle_root.join("assets/nested/ui.ttf"), b"corrupt").unwrap();
    seeddesk_atomic_file::write(bundle_root.join("assets/nested/mono.ttf"), b"corrupt").unwrap();
    let mut bad_theme = theme;
    bad_theme.bundle.as_mut().unwrap().assets[0].sha256 = "0".repeat(64);
    bad_theme.bundle.as_mut().unwrap().assets[1].sha256 = "1".repeat(64);
    let mut bad_avail = (*previous_available).clone();
    bad_avail.themes.push(repository::AvailableTheme {
        reference: reference.clone(),
        repository: Some("demo".into()),
        commit: Some(commit.into()),
        preview_owner: None,
        request: None,
        theme: Arc::new(bad_theme.clone()),
    });
    repository::adopt_available(Arc::new(bad_avail));
    assert_eq!(install(home.path(), &bad_theme).unwrap(), None);
    assert_eq!(installed_for(&bad_theme, Some(home.path())), None);
    let bad_snap = chosen(bad_theme, InterfaceFont::Original, MonospaceFont::Regular);
    assert_eq!(
        interface_font_name_with_home(&bad_snap, true, Some(home.path())),
        "Sans"
    );
    assert_eq!(
        monospace_font_name_with_home(&bad_snap, true, Some(home.path())),
        "DejaVu Sans Mono"
    );

    repository::adopt_available(previous_available);
}
