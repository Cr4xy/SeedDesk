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
    let (send, result) = mpsc::channel();
    let mut publication = Publication {
        job: Some(Job {
            theme: Arc::clone(&theme),
            result,
        }),
        ..Publication::default()
    };
    publication.complete();
    assert_eq!(publication.installed(&theme), None, "still being written");
    send.send(Ok(Some("SeedDesk-0123456789abcdef".into())))
        .unwrap();
    publication.complete();
    assert_eq!(
        publication.installed(&theme),
        Some("SeedDesk-0123456789abcdef")
    );
    assert_eq!(
        publication.installed(&Theme::original()),
        None,
        "an old completion names nothing under a new choice"
    );
    let (send, result) = mpsc::channel();
    publication.job = Some(Job {
        theme: Arc::clone(&theme),
        result,
    });
    send.send(Err(io::Error::from(io::ErrorKind::PermissionDenied)))
        .unwrap();
    publication.complete();
    assert_eq!(publication.installed(&theme), None);

    let home = tempfile::tempdir().unwrap();
    let wanted = generated(&theme).unwrap();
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
