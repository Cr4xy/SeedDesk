use super::*;
use std::{collections::BTreeMap, os::unix::fs::MetadataExt};

fn definitions(css: &str) -> BTreeMap<&str, &str> {
    css.lines()
        .filter_map(|line| {
            line.strip_prefix("@define-color ")?
                .strip_suffix(';')?
                .split_once(' ')
        })
        .collect()
}

#[test]
fn original_and_paper_css_follow_roles_and_builtin_bases() {
    for theme in [Theme::original(), theme::named("paper").unwrap()] {
        let generated = generated(&theme);
        for (path, css) in generated
            .files
            .iter()
            .filter(|(p, _)| p.ends_with("gtk.css"))
        {
            if theme.name == theme::ORIGINAL_NAME {
                let base = if *path == "gtk-3.0/gtk.css" {
                    "Adwaita"
                } else {
                    "Default"
                };
                assert_eq!(
                    css,
                    &format!(
                        "@import url(\"resource:///org/gtk/libgtk/theme/{base}/gtk-dark.css\");\n"
                    ),
                    "Original imports only the stock dark stylesheet, with no overrides"
                );
                continue;
            }
            let defined = definitions(css);
            let p = &theme.palette.widgets;
            for (name, expected) in [
                ("window_bg_color", p.shared_background),
                ("window_fg_color", p.shared_text),
                ("view_bg_color", p.shared_paper),
                ("view_fg_color", p.shared_text),
                ("headerbar_bg_color", p.shared_chrome),
                ("headerbar_fg_color", p.shared_text),
                ("card_bg_color", p.shared_tile),
                ("card_fg_color", p.shared_text),
                ("popover_bg_color", p.shared_dialog),
                ("popover_fg_color", p.shared_text),
                ("accent_color", p.shared_link),
                ("accent_bg_color", p.shared_button_primary),
                (
                    "accent_fg_color",
                    theme.accent.on_accent.unwrap_or(p.shared_text),
                ),
                ("selection_bg_color", p.shared_field_selection),
                ("selection_fg_color", p.shared_text),
                ("borders", p.shared_field_edge),
                ("warning_bg_color", theme.palette.shell.status.warning),
                ("warning_fg_color", theme.palette.shell.status.on_warning),
                ("error_bg_color", p.shared_button_danger),
                ("error_fg_color", p.shared_text_error),
                ("success_bg_color", p.shared_tile),
                ("success_fg_color", p.shared_text_success),
                ("seeddesk_focus", p.shared_field_edge_focused),
            ] {
                assert_eq!(
                    defined.get(name).copied(),
                    Some(css_color(expected).as_str()),
                    "{} {path} {name}",
                    theme.name
                );
            }
            let base = if *path == "gtk-3.0/gtk.css" {
                "Adwaita"
            } else {
                "Default"
            };
            let variant = if theme.scheme == Scheme::Dark {
                "-dark"
            } else {
                ""
            };
            assert!(css.starts_with(&format!(
                "@import url(\"resource:///org/gtk/libgtk/theme/{base}/gtk{variant}.css\");\n"
            )));
            assert!(css.contains(&format!(
                "border-radius: {}px",
                theme.shape.widgets.shared_radius
            )));
            assert!(css.contains(&format!(
                "outline-width: {}px",
                theme.shape.shell.focus_ring
            )));
        }
    }
    assert_eq!(
        css_color(Color::rgba(1, 2, 3, 128)),
        "rgba(1, 2, 3, 0.501961)"
    );
}

#[test]
fn content_names_change_with_colours_shapes_and_base_scheme() {
    let paper = theme::named("paper").unwrap();
    let name = generated(&paper).name;
    assert_eq!(name, generated(&paper).name);
    assert_eq!(name.len(), PREFIX.len() + 16);
    assert!(name
        .strip_prefix(PREFIX)
        .unwrap()
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    let mut changed = paper.clone();
    changed.palette.widgets.shared_background = Color::rgb(1, 2, 3);
    assert_ne!(name, generated(&changed).name);
    changed = paper.clone();
    changed.shape.widgets.shared_radius += 1;
    assert_ne!(name, generated(&changed).name);
    changed = paper.clone();
    changed.scheme = Scheme::Dark;
    assert_ne!(name, generated(&changed).name);
    changed = paper.clone();
    changed.shape.corners = CornerStyle::Cut;
    assert!(generated(&changed).files[1]
        .1
        .contains("entry, button, combobox { border-radius: 0px; }"));
    changed.shape.corners = CornerStyle::Square;
    assert!(generated(&changed).files[2]
        .1
        .contains("entry, button, combobox { border-radius: 0px; }"));
}

#[test]
fn installation_is_complete_idempotent_and_retires_only_generated_themes() {
    let home = tempfile::tempdir().unwrap();
    let root = directory(home.path());
    assert!(root.ends_with(".local/share/themes"));
    let original = Theme::original();
    let original_name = install(home.path(), &original).unwrap();
    assert_eq!(name_for(&original, Some(home.path())), original_name);
    assert!(ours(&root.join(&original_name)));
    let paper = theme::named("paper").unwrap();
    assert_eq!(name_for(&paper, Some(home.path())), "Adwaita");
    let name = install(home.path(), &paper).unwrap();
    assert!(!root.join(&original_name).exists());
    assert_eq!(name_for(&paper, Some(home.path())), name);
    assert!(ours(&root.join(&name)));
    assert!(installed(&root.join(&name), &generated(&paper)));
    assert_eq!(
        fs::metadata(root.join(&name)).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let inode = fs::metadata(root.join(&name).join("gtk-3.0/gtk.css"))
        .unwrap()
        .ino();
    assert_eq!(install(home.path(), &paper).unwrap(), name);
    assert_eq!(
        fs::metadata(root.join(&name).join("gtk-3.0/gtk.css"))
            .unwrap()
            .ino(),
        inode
    );
    let foreign = root.join("SeedDesk-0123456789abcdef");
    fs::create_dir(&foreign).unwrap();
    seeddesk_atomic_file::write(foreign.join("index.theme"), "a person's own theme").unwrap();
    let personal = root.join("SeedDesk-personal");
    fs::create_dir(&personal).unwrap();
    seeddesk_atomic_file::write(personal.join("index.theme"), MARKER).unwrap();
    let mut changed = paper.clone();
    changed.palette.widgets.shared_background = Color::rgb(3, 2, 1);
    let next = install(home.path(), &changed).unwrap();
    assert_ne!(name, next);
    assert!(!root.join(&name).exists());
    assert!(foreign.exists() && personal.exists());
    fs::remove_file(root.join(&next).join("gtk-4.0/gtk.css")).unwrap();
    assert_eq!(name_for(&changed, Some(home.path())), "Adwaita");
    assert_eq!(install(home.path(), &changed).unwrap(), next);
    assert!(installed(&root.join(&next), &generated(&changed)));
    install(home.path(), &original).unwrap();
    assert!(!root.join(&next).exists());
    assert!(foreign.exists() && personal.exists());
}

#[test]
fn failed_installation_and_stale_completions_never_publish_a_missing_theme() {
    let home = tempfile::tempdir().unwrap();
    let paper = Arc::new(theme::named("paper").unwrap());
    let target = directory(home.path()).join(generated(&paper).name);
    fs::create_dir_all(&target).unwrap();
    seeddesk_atomic_file::write(target.join("index.theme"), "personal").unwrap();
    assert_eq!(
        install(home.path(), &paper).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(name_for(&paper, Some(home.path())), "Adwaita");
    assert_eq!(
        fs::read_to_string(target.join("index.theme")).unwrap(),
        "personal"
    );
    let (send, result) = mpsc::channel();
    let mut publication = Publication {
        job: Some(Job {
            theme: Arc::clone(&paper),
            result,
        }),
        ..Publication::default()
    };
    publication.complete();
    assert_eq!(publication.name(&paper), "Adwaita");
    send.send(Ok("SeedDesk-0123456789abcdef".into())).unwrap();
    publication.complete();
    assert_eq!(publication.name(&paper), "SeedDesk-0123456789abcdef");
    assert_eq!(
        publication.name(&Theme::original()),
        "Adwaita-dark",
        "an old completion cannot publish under a new choice"
    );
    let (send, result) = mpsc::channel();
    publication.job = Some(Job {
        theme: Arc::clone(&paper),
        result,
    });
    send.send(Err(io::Error::from(io::ErrorKind::PermissionDenied)))
        .unwrap();
    publication.complete();
    assert_eq!(publication.name(&paper), "Adwaita");
}
