use super::super::{adopt, color_for, rgba, AccentPalette, Preferences, Role, Snapshot};
use super::*;

pub(super) struct AdoptedAppearance(Snapshot);

impl AdoptedAppearance {
    pub(super) fn guard() -> Self {
        Self(super::super::current())
    }

    pub(super) fn adopt(snapshot: Snapshot) -> Self {
        let guard = Self::guard();
        adopt(snapshot);
        guard
    }
}

impl Drop for AdoptedAppearance {
    fn drop(&mut self) {
        adopt(self.0.clone());
    }
}

pub(super) fn choosing(name: &str) -> Snapshot {
    Snapshot {
        preferences: Preferences {
            theme: ThemeName::new(name).expect("a name a preference holds"),
            ..Preferences::default()
        },
        ..Snapshot::default()
    }
}

pub(super) fn shipped_themes() -> Vec<Theme> {
    SHIPPED
        .iter()
        .map(|shipped| Theme::parse(shipped.file).expect("every shipped theme parses"))
        .collect()
}

pub(super) fn frame_dir() -> std::path::PathBuf {
    let directory = std::path::PathBuf::from(
        std::env::var_os("SEEDDESK_APP_FRAME_DIR")
            .expect("name the directory to write it in with SEEDDESK_APP_FRAME_DIR"),
    );
    std::fs::create_dir_all(&directory).expect("the directory can be made");
    directory
}

fn write_frame_artifact(file_name: &str, content: impl AsRef<[u8]>) {
    seeddesk_atomic_file::write(frame_dir().join(file_name), content).expect("written");
}

pub(super) fn mutate_published(
    published: &Published,
    edit: impl FnOnce(&mut serde_json::Value),
) -> Result<Published, String> {
    let mut document: serde_json::Value =
        serde_json::from_slice(&published.to_bytes().expect("written")).expect("json");
    edit(&mut document);
    Published::read(&serde_json::to_vec(&document).expect("bytes"))
}

#[track_caller]
pub(super) fn assert_err_contains<T: std::fmt::Debug, E: std::fmt::Display>(
    result: Result<T, E>,
    needles: &[&str],
) -> String {
    let error = result.unwrap_err().to_string();
    for needle in needles {
        assert!(error.contains(needle), "missing {needle:?}: {error}");
    }
    error
}

#[track_caller]
fn assert_refused_everywhere(theme_name: &str, written: &str, needles: &[&str]) {
    assert_err_contains(Theme::parse(written), needles);
    assert_err_contains(repository::validate_theme(theme_name, written), needles);
}

const ROLES: [Role; 10] = [
    Role::Background,
    Role::Surface,
    Role::Text,
    Role::MutedText,
    Role::Accent,
    Role::Selection,
    Role::OnAccent,
    Role::ActiveControl,
    Role::PressedControl,
    Role::Focus,
];

/// A spread of chosen colours: the four SeedDesk once offered by name, the
/// extremes, and saturated primaries the derivation has to lift.
const ACCENTS: [[u8; 3]; 9] = [
    [116, 172, 248],
    [90, 200, 183],
    [184, 157, 246],
    [236, 150, 183],
    [0, 0, 0],
    [255, 255, 255],
    [255, 0, 0],
    [0, 0, 255],
    [30, 60, 20],
];

fn with_accent(accent: Accent) -> Snapshot {
    Snapshot {
        preferences: Preferences {
            accent,
            ..Preferences::default()
        },
        ..Snapshot::default()
    }
}

#[test]
fn every_premultiplied_colour_comes_back_exactly_as_it_was_written() {
    for alpha in 0..=255_u8 {
        for channel in 0..=alpha {
            let written = [channel, channel, alpha - channel, alpha];
            assert_eq!(
                Color::from_premultiplied(written).premultiplied(),
                if alpha == 0 { [0; 4] } else { written },
                "{written:?}"
            );
        }
    }
}

#[test]
fn a_colour_is_written_and_read_as_hexadecimal_digits() {
    assert_eq!(Color::rgb(26, 26, 26).hex(), "#1a1a1a");
    assert_eq!(Color::rgba(0, 0, 0, 112).hex(), "#00000070");
    assert_eq!(Color::parse("#1a1a1a"), Ok(Color::rgb(26, 26, 26)));
    assert_eq!(Color::parse("#4AAA5A60"), Ok(Color::rgba(74, 170, 90, 96)));
    for refused in ["1a1a1a", "#12345", "#1234567", "#gggggg", "", "#"] {
        assert!(Color::parse(refused).is_err(), "{refused:?}");
    }
    assert_eq!(Color::from_argb(0xff2f_4266).argb(), 0xff2f_4266);
    assert_eq!(
        Color::from_argb(0x8011_2233).to_rgba(),
        [0x11, 0x22, 0x33, 0x80]
    );
}

/// Original as the families' constants write it: the values its surfaces
/// were drawn with before themes existed.
fn original_from_constants() -> Theme {
    Theme {
        schema: FILE_SCHEMA,
        name: ORIGINAL_NAME.to_owned(),
        label: "Original".to_owned(),
        scheme: Scheme::Dark,
        keeps_own_accent: false,
        accent: AccentRoles::NONE,
        palette: Palette {
            shell: shell::ShellPalette::ORIGINAL,
            widgets: widgets::WidgetPalette::ORIGINAL,
            forms: forms::FormPalette::ORIGINAL,
            settings: settings::SettingsPalette::ORIGINAL,
            mutator: mutator::MutatorPalette::ORIGINAL,
        },
        typography: Typography::ORIGINAL,
        shape: Shape::ORIGINAL,
        spacing: Spacing::ORIGINAL,
        elevation: Elevation::ORIGINAL,
        skin_recipes: SkinRecipes::default(),
        layout: layout::ShellLayout::ORIGINAL,
        sounds: sounds::Sounds::original(),
        icons: Icons::ORIGINAL,
        motion: Motion::ORIGINAL,
        daylight: Default::default(),
        scenes: Scenes::NONE,
        reactions: Reactions::NONE,
        particles: particles::Particles::default(),
        bundle: None,
    }
}

fn written(theme: &Theme) -> String {
    let mut text = serde_json::to_string_pretty(theme).expect("a theme serialises");
    text.push('\n');
    text
}

#[test]
fn original_s_file_holds_exactly_the_values_its_surfaces_were_drawn_with() {
    let file = SHIPPED[0].file;
    assert_eq!(SHIPPED[0].name, ORIGINAL_NAME, "Original ships first");
    let constants = original_from_constants();
    assert!(
        file == written(&constants),
        "themes/original.json no longer matches the families' ORIGINAL constants; write it anew \
         with `make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/original-theme \
         ./scripts/cargo.sh test -p seeddesk-appearance --lib -- --ignored write_original_theme_file'`, \
         then copy .artifacts/original-theme/original.json over it"
    );
    assert_eq!(Theme::parse(file).expect("Original parses"), constants);
    assert_eq!(Theme::original(), constants);
}

/// Writes `themes/original.json` anew from the families' constants after a
/// deliberate edit of Original, into the directory `SEEDDESK_APP_FRAME_DIR`
/// names: a test runs with the checkout read-only.
#[test]
#[ignore = "manual diagnostic run by hand to write Original's theme file after a deliberate edit"]
fn write_original_theme_file() {
    write_frame_artifact("original.json", written(&original_from_constants()));
}

#[test]
fn original_is_written_down_and_read_back_unchanged() {
    let original = Theme::original();
    let written = serde_json::to_string_pretty(&original).expect("Original serialises");
    let read: Theme = serde_json::from_str(&written).expect("Original reads back");
    assert_eq!(read, original);
    assert!(written.contains("\"panel\": \"#1a1a1a\""), "{written}");
    assert!(
        written.contains("\"snip_veil\": \"#00000070\""),
        "{written}"
    );
    assert!(
        written.contains("\"accent\": null"),
        "Original leaves its accent roles to each surface"
    );
}

#[test]
fn bundle_background_image_loads_samples_rotates_and_stays_exclusive() {
    use super::super::{adopt, Image, Snapshot, TrustedSurface};

    let theme = named("kohaku").unwrap();
    let bg = ThemeBackgroundImage::for_theme(&theme).expect("kohaku declares a background image");
    assert_eq!(bg.theme_name, "kohaku");
    assert_eq!(bg.asset_id, "koi");
    assert_eq!(bg.path, "assets/koi.png");
    assert!(bg.rotate_portrait);
    assert_eq!(bg.source, BackgroundImageSource::Shipped);
    let bytes = bg.read_bytes(None).expect("shipped background image reads");
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));

    // Respects high_contrast, screen_effects, and TrustedSurface.
    let _guard = AdoptedAppearance::adopt(choosing("kohaku"));
    assert_eq!(ThemeBackgroundImage::current(), Some(bg.clone()));
    {
        let _trusted = TrustedSurface::enter();
        assert_eq!(ThemeBackgroundImage::current(), None);
    }
    let mut snapshot = choosing("kohaku");
    snapshot.preferences.high_contrast = true;
    adopt(snapshot.clone());
    assert_eq!(ThemeBackgroundImage::current(), None);
    snapshot.preferences.high_contrast = false;
    snapshot.preferences.screen_effects = false;
    adopt(snapshot);
    assert_eq!(ThemeBackgroundImage::current(), None);

    // Sampling: rotate_portrait=true rotates 90 degrees clockwise on portrait displays;
    // rotate_portrait=false keeps portrait displays unrotated.
    let image = Image {
        width: 2,
        height: 1,
        pixels: vec![10, 20, 30, 255, 200, 210, 220, 255],
    };
    let mut rotated = bg.clone();
    rotated.rotate_portrait = true;
    assert_eq!(rotated.sample(&image, [2, 1], [0, 0]), [10, 20, 30, 255]);
    assert_eq!(rotated.sample(&image, [1, 2], [0, 0]), [10, 20, 30, 255]);
    assert_eq!(rotated.sample(&image, [1, 2], [0, 1]), [200, 210, 220, 255]);
    let mut unrotated = bg;
    unrotated.rotate_portrait = false;
    // Unrotated centre-fill of a 2x1 image into 1x2 crops horizontally to x=0..1 or x=1.
    assert_eq!(
        unrotated.sample(&image, [1, 2], [0, 0]),
        unrotated.sample(&image, [1, 2], [0, 1])
    );

    // Exclusivity with a bundle's living background.
    let mut bundle_both = theme.clone();
    let paper_bg = named("paper")
        .unwrap()
        .bundle
        .unwrap()
        .materials
        .into_iter()
        .find(|m| m.role == BundleMaterialRole::LivingBackground)
        .expect("paper ships a LivingBackground bundle material");
    bundle_both
        .bundle
        .as_mut()
        .unwrap()
        .materials
        .push(paper_bg);
    assert_err_contains(
        Theme::parse(&written(&bundle_both)),
        &["either a background image or a living background"],
    );

    // Asset Repository theme background image resolves from materialized bundle_dir
    // even when loaded via Published (which omits `bundle`).
    let home = std::env::temp_dir().join(format!(
        "seeddesk-bg-image-repo-{}-{}",
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_dir_all(&home);
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&13_u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&2_u32.to_be_bytes());
    png.extend_from_slice(&2_u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    let png_sha256 = bundle_assets::sha256_hex(&png);
    let bundle_root = repository::bundle_dir(&home, "demo", "canvas", commit);
    std::fs::create_dir_all(bundle_root.join("assets")).unwrap();
    seeddesk_atomic_file::write(bundle_root.join("assets/backdrop.png"), &png).unwrap();

    let reference = repository::reference("demo", "canvas").unwrap();
    let mut repo_theme = Theme::original();
    repo_theme.name = reference.clone();
    repo_theme.label = "Canvas".into();
    repo_theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![BundleAsset {
            id: "backdrop".into(),
            kind: BundleAssetKind::Texture,
            path: "assets/backdrop.png".into(),
            sha256: png_sha256,
            max_bytes: png.len() as u64,
        }],
        materials: Vec::new(),
        wasm: None,
        accent: None,
        background_image: Some(BundleBackgroundImage {
            asset: "backdrop".into(),
            rotate_portrait: false,
        }),
        fonts: BundleFonts::default(),
    });
    let previous_available = repository::available();
    let mut next_available = (*previous_available).clone();
    next_available.themes.push(repository::AvailableTheme {
        reference: reference.clone(),
        repository: Some("demo".into()),
        commit: Some(commit.into()),
        preview_owner: None,
        request: None,
        theme: Arc::new(repo_theme.clone()),
    });
    repository::adopt_available(Arc::new(next_available));
    let published = Published {
        accent: Accent::ORIGINAL,
        theme: repo_theme,
    };
    let read = Published::read(&published.to_bytes().unwrap()).unwrap();
    assert!(read.theme.bundle.is_none());
    let mut repo_snap = Snapshot::default();
    repo_snap.preferences.theme = ThemeName::new(&reference).unwrap();
    repo_snap.theme = Some(Arc::new(read));
    adopt(repo_snap);
    let resolved =
        ThemeBackgroundImage::current().expect("repository theme resolves background image");
    assert_eq!(resolved.theme_name, reference);
    assert_eq!(resolved.asset_id, "backdrop");
    assert!(!resolved.rotate_portrait);
    assert_eq!(
        resolved.read_bytes(Some(&home)).unwrap().as_ref(),
        png.as_slice()
    );
    repository::adopt_available(previous_available);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn theme_background_image_read_bytes_verifies_sha256_and_trust_budgets() {
    let home = std::env::temp_dir().join(format!(
        "seeddesk-bg-image-trust-{}-{}",
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_dir_all(&home);
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let png_ihdr = |width: u32, height: u32, interlace: u8| {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13_u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, interlace, 0, 0, 0, 0]);
        png
    };
    let bundle_root = repository::bundle_dir(&home, "demo", "canvas", commit);
    std::fs::create_dir_all(bundle_root.join("assets")).unwrap();

    // 1. SHA-256 mismatch is refused for both Repository and Shipped sources.
    let small_png = png_ihdr(16, 16, 0);
    seeddesk_atomic_file::write(bundle_root.join("assets/backdrop.png"), &small_png).unwrap();
    let mut repo_bg = ThemeBackgroundImage {
        theme_name: "repository:demo:canvas".into(),
        asset_id: "backdrop".into(),
        path: "assets/backdrop.png".into(),
        sha256: "0".repeat(64),
        max_bytes: small_png.len() as u64,
        rotate_portrait: false,
        source: BackgroundImageSource::Repository {
            repository: "demo".into(),
            id: "canvas".into(),
            commit: commit.into(),
            preview: false,
        },
    };
    assert_err_contains(repo_bg.read_bytes(Some(&home)), &["SHA-256"]);

    let mut shipped_bg =
        ThemeBackgroundImage::for_theme(&named("kohaku").unwrap()).expect("kohaku bg");
    shipped_bg.sha256 = "0".repeat(64);
    assert_err_contains(shipped_bg.read_bytes(None), &["SHA-256"]);

    // 2. Interlaced PNG is refused even when SHA-256 matches.
    let interlaced = png_ihdr(16, 16, 1);
    seeddesk_atomic_file::write(bundle_root.join("assets/backdrop.png"), &interlaced).unwrap();
    repo_bg.sha256 = bundle_assets::sha256_hex(&interlaced);
    repo_bg.max_bytes = interlaced.len() as u64;
    assert_err_contains(repo_bg.read_bytes(Some(&home)), &["interlaced"]);

    // 3. Trust-appropriate budgets: 2049x1 PNG exceeds STRICT_UNTRUSTED (2048px)
    //    when the repository is unlisted or External, and succeeds once listed CoDev.
    let wide = png_ihdr(2049, 1, 0);
    seeddesk_atomic_file::write(bundle_root.join("assets/backdrop.png"), &wide).unwrap();
    repo_bg.sha256 = bundle_assets::sha256_hex(&wide);
    repo_bg.max_bytes = wide.len() as u64;
    assert_err_contains(repo_bg.read_bytes(Some(&home)), &["2048"]);

    let repo_list = repository::repository_list_path(&home);
    std::fs::create_dir_all(repo_list.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(
        &repo_list,
        br#"{"schema":2,"repositories":[{"name":"demo","url":"https://example.invalid/demo.git","trust":"external","approved_commit":"0123456789abcdef0123456789abcdef01234567"}]}"#,
    )
    .unwrap();
    assert_err_contains(repo_bg.read_bytes(Some(&home)), &["2048"]);

    seeddesk_atomic_file::write(
        &repo_list,
        br#"{"schema":2,"repositories":[{"name":"demo","url":"https://example.invalid/demo.git","trust":"co_dev"}]}"#,
    )
    .unwrap();
    assert_eq!(
        repo_bg.read_bytes(Some(&home)).unwrap().as_ref(),
        wide.as_slice()
    );

    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_theme_file_naming_a_role_nobody_knows_is_refused() {
    let mut written = serde_json::to_value(Theme::original()).expect("Original serialises");
    written["palette"]["shell"]["panle"] = serde_json::json!("#1a1a1a");
    assert!(serde_json::from_value::<Theme>(written).is_err());
}

#[test]
fn the_original_palette_answer_resolves_to_original_itself() {
    assert_eq!(
        Theme::original().resolved(Accent::ORIGINAL),
        Theme::original()
    );
}

#[test]
fn a_chosen_accent_gives_every_role_the_shade_seeddesk_has_always_derived() {
    for rgb in ACCENTS {
        let palette = AccentPalette::of(rgb);
        let roles = AccentRoles::chosen(rgb);
        for role in ROLES {
            let derived = match role {
                Role::Accent | Role::Focus => Some(palette.accent),
                Role::Selection => Some(palette.selection),
                Role::ActiveControl => Some(palette.active_control),
                Role::PressedControl => Some(palette.pressed_control),
                Role::OnAccent => Some(palette.on_accent),
                Role::Background | Role::Surface | Role::Text | Role::MutedText => None,
            };
            assert_eq!(
                roles.role(role).map(Color::argb),
                derived,
                "{rgb:?} {role:?}"
            );
            assert_eq!(
                color_for(Accent::from_rgb(rgb), 0xff12_3456, role),
                derived.unwrap_or(0xff12_3456),
                "{rgb:?} {role:?}"
            );
        }
    }
}

#[test]
fn colours_a_surface_declares_itself_follow_the_adopted_accent_as_they_always_did() {
    let _guard = AdoptedAppearance::guard();
    for rgb in ACCENTS {
        adopt(with_accent(Accent::from_rgb(rgb)));
        let palette = AccentPalette::of(rgb);
        for alpha in [255_u8, 96, 1] {
            let original = [28, 64, 34, alpha].map(|channel| channel.min(alpha));
            let mapped = palette.selection.to_be_bytes();
            let premultiplied =
                |channel: u8| ((u16::from(channel) * u16::from(alpha) + 127) / 255) as u8;
            assert_eq!(
                rgba(original, Role::Selection),
                [
                    premultiplied(mapped[1]),
                    premultiplied(mapped[2]),
                    premultiplied(mapped[3]),
                    alpha
                ],
                "{rgb:?} at {alpha}"
            );
            assert_eq!(rgba(original, Role::Surface), original);
        }
        for role in ROLES {
            assert_eq!(
                super::super::color(0xff2f_4266, role),
                color_for(Accent::from_rgb(rgb), 0xff2f_4266, role),
                "{rgb:?} {role:?}"
            );
        }
    }
    adopt(with_accent(Accent::ORIGINAL));
    for role in ROLES {
        assert_eq!(super::super::color(0xff2f_4266, role), 0xff2f_4266);
        assert_eq!(rgba([44, 74, 50, 255], role), [44, 74, 50, 255]);
    }
}

#[test]
fn the_shell_s_accent_type_roles_take_a_chosen_accent_at_their_own_opacity() {
    let rgb = [184, 157, 246];
    let roles = AccentRoles::chosen(rgb);
    let resolved = Theme::original().resolved(Accent::from_rgb(rgb));
    let shell = &resolved.palette.shell;
    let original = Theme::original();
    assert_eq!(Some(shell.menu_hover), roles.selection);
    assert_eq!(Some(shell.seed), roles.accent);
    assert_eq!(Some(shell.focus_border), roles.focus);
    assert_eq!(
        shell.window_snap_preview,
        roles
            .selection
            .expect("a chosen accent sets every role")
            .with_alpha(96)
    );
    // Roles that only look like the accent keep their own colour.
    assert_eq!(
        shell.widget_pick_caption_edge,
        original.palette.shell.widget_pick_caption_edge
    );
    assert_eq!(
        shell.portal_selected,
        original.palette.shell.portal_selected
    );
    assert_eq!(shell.panel, original.palette.shell.panel);
    assert_eq!(resolved.accent, roles);
}

#[test]
fn the_current_theme_is_the_adopted_appearance_s_and_is_kept_between_asks() {
    let _guard = AdoptedAppearance::adopt(with_accent(Accent::ORIGINAL));
    let first = current();
    assert!(
        Arc::ptr_eq(&first, &current()),
        "asked again, the same theme"
    );
    assert_eq!(*first, Theme::original());
    adopt(with_accent(Accent::from_rgb([90, 200, 183])));
    let accented = current();
    assert_eq!(accented.accent, AccentRoles::chosen([90, 200, 183]));
    assert_eq!(
        with(|theme| theme.palette.shell.menu_hover),
        AccentRoles::chosen([90, 200, 183])
            .selection
            .expect("a chosen accent sets the selection")
    );
    adopt(with_accent(Accent::ORIGINAL));
    assert_eq!(*current(), Theme::original());
}

#[test]
fn the_current_theme_follows_every_adoption_and_outlives_a_change_of_text_size() {
    let _guard = AdoptedAppearance::adopt(Snapshot::default());
    let before = repository::available();
    let original = current();

    // Only the text size changes, then comes back, as a dense pane has it.
    let mut scaled = Snapshot::default();
    scaled.preferences.text_size = super::super::TextSize::from_percent(150);
    adopt(scaled);
    assert!(Arc::ptr_eq(&original, &current()));
    with(|theme| assert!(std::ptr::eq(theme, &raw const *original)));
    adopt(Snapshot::default());
    assert!(Arc::ptr_eq(&original, &current()));

    // The same choice, published at another hour of the day.
    let mut hours = choosing("hours");
    let shades = [Color::rgb(1, 2, 3), Color::rgb(4, 5, 6)].map(|panel| {
        let mut theme = Theme::original();
        theme.name = "hours".into();
        theme.palette.shell.panel = panel;
        (panel, theme)
    });
    for (panel, theme) in &shades {
        hours.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme: theme.clone(),
        }));
        adopt(hours.clone());
        assert_eq!(with(|theme| theme.palette.shell.panel), *panel);
        assert_eq!(*current(), *theme);
    }
    hours.preferences.theme = ThemeName::original();
    adopt(hours);
    assert_eq!(*current(), Theme::original());

    // A theme's repository comes and goes under one adopted choice.
    adopt(choosing("repository:one:paper"));
    assert_eq!(current().name, "original");
    let mut theme = Theme::original();
    theme.name = "paper".into();
    theme.palette.shell.panel = Color::rgb(7, 8, 9);
    let catalogue = repository::RepositoryThemes {
        themes: vec![repository::RepositoryTheme {
            request: None,
            repository: "one".into(),
            id: "paper".into(),
            commit: "a".repeat(40),
            theme,
        }],
        ..Default::default()
    };
    let available = Arc::new(repository::AvailableThemes::of(&catalogue, None));
    repository::adopt_available(Arc::clone(&available));
    let paper = current();
    assert_eq!(paper.palette.shell.panel, Color::rgb(7, 8, 9));
    repository::adopt_available(available);
    assert!(Arc::ptr_eq(&paper, &current()), "the same themes as before");
    repository::adopt_available(Arc::new(repository::AvailableThemes::default()));
    assert_eq!(with(|theme| theme.name.clone()), "original");

    adopt(with_accent(Accent::from_rgb([90, 200, 183])));
    let accented = AccentRoles::chosen([90, 200, 183]);
    assert_eq!(with(|theme| theme.accent), accented);
    std::thread::spawn(|| assert_eq!(*current(), Theme::original()))
        .join()
        .unwrap();
    assert_eq!(with(|theme| theme.accent), accented);

    repository::adopt_available(before);
}

#[test]
fn a_theme_being_read_may_adopt_another_appearance() {
    let _guard = AdoptedAppearance::adopt(with_accent(Accent::ORIGINAL));
    with(|outer| {
        adopt(with_accent(Accent::from_rgb([90, 200, 183])));
        let accented = AccentRoles::chosen([90, 200, 183]);
        assert_eq!(with(|theme| theme.accent), accented);
        assert_eq!(current().accent, accented);
        assert_eq!(*outer, Theme::original(), "the theme being read stands");
    });
    let kept = current();
    assert_eq!(kept.accent, AccentRoles::chosen([90, 200, 183]));
    assert!(Arc::ptr_eq(&kept, &current()));
}

#[test]
fn the_mutator_s_accent_type_roles_take_a_chosen_accent_and_nothing_else_does() {
    let rgb = [90, 200, 183];
    let roles = AccentRoles::chosen(rgb);
    let resolved = Theme::original().resolved(Accent::from_rgb(rgb));
    let original = Theme::original();
    let mutator = &resolved.palette.mutator;
    assert_eq!(Some(mutator.field.caret), roles.focus);
    assert_eq!(Some(mutator.window.selection), roles.selection);
    assert_eq!(Some(mutator.button.action), roles.active_control);
    // A role that only shares a followed role's value today keeps its own.
    assert_eq!(
        mutator.transcript.mark_reading,
        original.palette.mutator.transcript.mark_reading
    );
    assert_eq!(mutator.card.fill, original.palette.mutator.card.fill);
    assert_eq!(
        mutator.status.running,
        original.palette.mutator.status.running
    );
    assert_eq!(resolved.typography.mutator, original.typography.mutator);
    assert_eq!(resolved.shape.mutator, original.shape.mutator);
    assert_eq!(resolved.spacing.mutator, original.spacing.mutator);
}

#[test]
fn a_mutator_role_nobody_knows_is_refused() {
    let mut written = serde_json::to_value(Theme::original()).expect("Original serialises");
    written["palette"]["mutator"]["card"]["fil"] = serde_json::json!("#1f222b");
    assert!(serde_json::from_value::<Theme>(written).is_err());
    let mut written = serde_json::to_value(Theme::original()).expect("Original serialises");
    written["shape"]["mutator"]["card"]["radius"] = serde_json::json!(4);
    let read: Theme = serde_json::from_value(written).expect("a corner is a plain number");
    assert_eq!(read.shape.mutator.card.radius, 4);
}

/// The families the VM harness finds SeedDesk's own controls on a screendump
/// by: Original's shell and Mutator, written down the way a theme file writes
/// them.
fn original_for_the_vm_harness() -> String {
    let original = Theme::original();
    let written = serde_json::json!({
        "shell": {
            "palette": &original.palette.shell,
            "typography": &original.typography.shell,
            "shape": &original.shape.shell,
            "spacing": &original.spacing.shell,
            "elevation": &original.elevation.shell,
        },
        "mutator": {
            "palette": &original.palette.mutator,
            "typography": &original.typography.mutator,
            "shape": &original.shape.mutator,
            "spacing": &original.spacing.mutator,
            "elevation": &original.elevation.mutator,
        },
    });
    let mut text = serde_json::to_string_pretty(&written).expect("Original serialises");
    text.push('\n');
    text
}

#[test]
fn the_vm_harness_reads_original_exactly_as_the_theme_writes_it() {
    let committed = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/vm/vm_acceptance/original_theme.json"
    ));
    assert!(
        committed == original_for_the_vm_harness(),
        "tests/vm/vm_acceptance/original_theme.json no longer matches Original; write it anew with \
         `make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/original-theme ./scripts/cargo.sh \
         test -p seeddesk-appearance --lib -- --ignored write_original_theme_for_the_vm_harness'`, then \
         copy .artifacts/original-theme/original_theme.json over it and commit it"
    );
}

/// Writes original_theme.json for the VM harness into SEEDDESK_APP_FRAME_DIR (the only writable dir
/// in read-only test runs) after editing Original's shell or Mutator.
#[test]
#[ignore = "manual diagnostic run by hand to write the VM harness's copy of Original after a deliberate edit"]
fn write_original_theme_for_the_vm_harness() {
    write_frame_artifact("original_theme.json", original_for_the_vm_harness());
}

#[test]
fn readability_paths_name_colour_roles_and_see_through_grounds_say_what_they_stand_on() {
    for theme in shipped_themes() {
        let problems = readability::unmeasurable(&theme);
        assert!(
            problems.is_empty(),
            "{}: {}",
            theme.name,
            problems.join("\n")
        );
    }
    let colours = readability::colours(&Theme::original());
    for status in readability::statuses() {
        for path in [
            status.warning,
            status.error,
            status.success,
            Some(status.accent),
        ]
        .into_iter()
        .flatten()
        {
            assert!(colours.contains_key(path), "{path} names no colour role");
        }
    }
}

#[test]
fn denominator_metrics_are_positive_at_every_admission_boundary() {
    for shipped in SHIPPED {
        for path in [
            "/spacing/shell/start_row_height",
            "/typography/shell/detail/line_height",
            "/spacing/widgets/shared_row_height",
        ] {
            for value in [i32::MIN, -1, 0, 1, 17, i32::MAX] {
                let mut written: serde_json::Value = serde_json::from_str(shipped.file).unwrap();
                *written.pointer_mut(path).unwrap() = value.into();
                let written = written.to_string();
                let field = path[1..].replace('/', ".");
                if value <= 0 {
                    assert_refused_everywhere(
                        shipped.name,
                        &written,
                        &[&field, &value.to_string()],
                    );
                } else {
                    let parsed = Theme::parse(&written).unwrap();
                    if parsed
                        .bundle
                        .as_ref()
                        .is_some_and(ThemeBundleSpec::claims_built_in_wasm)
                    {
                        let mut repo_written: serde_json::Value =
                            serde_json::from_str(&written).unwrap();
                        repo_written
                            .pointer_mut("/bundle")
                            .and_then(serde_json::Value::as_object_mut)
                            .unwrap()
                            .remove("wasm");
                        let mut expected = parsed.clone();
                        expected.bundle.as_mut().unwrap().wasm = None;
                        assert_eq!(
                            repository::validate_theme(shipped.name, &repo_written.to_string())
                                .unwrap(),
                            expected
                        );
                    } else {
                        assert_eq!(
                            repository::validate_theme(shipped.name, &written).unwrap(),
                            parsed
                        );
                    }
                    assert_eq!(
                        serde_json::to_value(parsed).unwrap().pointer(path).unwrap(),
                        value
                    );
                }
            }
        }
    }
    let mut original = Theme::original();
    original.shape.shell.edge = 0;
    original.shape.shell.radius.small = 0;
    assert_eq!(
        Theme::parse(&serde_json::to_string(&original).unwrap()).unwrap(),
        original
    );
}

#[test]
fn the_smallest_positive_metric_stays_positive_at_checked_text_sizes() {
    let guard = AdoptedAppearance::guard();
    for text_size in super::super::TextSize::CHECKED {
        let mut snapshot = guard.0.clone();
        snapshot.preferences.text_size = text_size;
        adopt(snapshot);
        assert!(super::super::metric(1) > 0, "{text_size:?}");
        assert_eq!(super::super::metric(0), 0);
    }
}

#[test]
fn text_sizes_outside_eight_to_ninety_six_pixels_are_refused_at_every_admission_boundary() {
    // One size role of each kind: a shell text style, a named family size
    // and one nested in the Mutator's families.
    for path in [
        "/typography/shell/body/size",
        "/typography/settings/page_bluetooth_title_size",
        "/typography/mutator/sidebar/chat_title",
    ] {
        for (value, admitted) in [
            (0.0, false),
            (-12.0, false),
            (7.9, false),
            (8.0, true),
            (13.0, true),
            (96.0, true),
            (96.5, false),
            (1.0e30, false),
        ] {
            let mut written = serde_json::to_value(Theme::original()).unwrap();
            *written.pointer_mut(path).unwrap() = value.into();
            let written = written.to_string();
            let field = format!(
                "typography{}",
                path["/typography".len()..].replace('/', ".")
            );
            if admitted {
                assert_eq!(
                    repository::validate_theme(ORIGINAL_NAME, &written).unwrap(),
                    Theme::parse(&written).unwrap(),
                    "{path} at {value}"
                );
            } else {
                assert_refused_everywhere(
                    ORIGINAL_NAME,
                    &written,
                    &[&field, "from 8 to 96 logical pixels"],
                );
            }
        }
    }
    for size in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut theme = Theme::original();
        theme.typography.shell.clock.size = size;
        assert_err_contains(
            theme.validate(),
            &["typography.shell.clock.size is not a number"],
        );
    }
}

#[test]
fn every_text_size_role_is_measured_and_every_shipped_theme_keeps_inside_the_bounds() {
    let original = Theme::original();
    let sizes = original.typography.sizes();
    for family in ["shell", "widgets", "forms", "settings", "mutator"] {
        assert!(
            sizes
                .iter()
                .any(|(path, _)| path.starts_with(&format!("typography.{family}."))),
            "no size of the {family} family is measured"
        );
    }
    assert!(
        sizes.iter().all(|(path, _)| !path.ends_with("line_height")),
        "the room a line takes is not a text size"
    );
    for theme in shipped_themes() {
        for (path, size) in theme.typography.sizes() {
            let size = size.unwrap_or_else(|| panic!("{} {path} is not a number", theme.name));
            assert!(
                Typography::SIZES.contains(&size),
                "{} sets {path} at {size}",
                theme.name
            );
        }
    }
}

#[test]
fn a_see_through_curtain_is_refused_at_the_step_of_the_day_that_shows_it() {
    let mut theme = Theme::original();
    theme.palette.shell.curtain = Color::rgba(13, 13, 13, 0xfe);
    assert_err_contains(theme.validate(), &["shell.curtain must be opaque (at day)"]);
    assert_err_contains(
        Theme::parse(&serde_json::to_string(&theme).unwrap()),
        &["shell.curtain must be opaque"],
    );

    // A turning theme whose curtain is opaque by day but not at night.
    let mut theme = Theme::original();
    theme.name = "night-curtain".to_owned();
    theme.keeps_own_accent = true;
    let night = |curtain: &str| {
        Some(daylight::Variant {
            tint: None,
            palette: serde_json::from_value(serde_json::json!({ "shell": { "curtain": curtain } }))
                .unwrap(),
        })
    };
    theme.daylight.night = night("#0d0d0d80");
    assert_err_contains(
        theme.validate(),
        &["shell.curtain must be opaque (at night)"],
    );
    let written = serde_json::to_string(&theme).unwrap();
    assert_refused_everywhere("night-curtain", &written, &["shell.curtain must be opaque"]);

    theme.daylight.night = night("#101010");
    theme.validate().unwrap();
}

#[test]
fn bundle_fonts_schema_validation_and_role_fallback() {
    let valid_sha = "a".repeat(64);
    let bundle = ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![
            BundleAsset {
                id: "ui-font".into(),
                kind: BundleAssetKind::Font,
                path: "assets/ui.ttf".into(),
                sha256: valid_sha.clone(),
                max_bytes: 64 * 1024,
            },
            BundleAsset {
                id: "mono-font".into(),
                kind: BundleAssetKind::Font,
                path: "assets/mono.ttf".into(),
                sha256: valid_sha.clone(),
                max_bytes: 64 * 1024,
            },
            BundleAsset {
                id: "pic".into(),
                kind: BundleAssetKind::Texture,
                path: "assets/pic.png".into(),
                sha256: valid_sha,
                max_bytes: 64 * 1024,
            },
        ],
        materials: Vec::new(),
        wasm: None,
        accent: None,
        background_image: None,
        fonts: BundleFonts {
            interface: Some("ui-font".into()),
            heading: None,
            display: None,
            monospace: Some("mono-font".into()),
        },
    };
    bundle.validate().expect("valid bundle.fonts");

    // Empty BundleFonts is omitted when serialized so existing themes stay byte-for-byte identical.
    let empty_bundle = ThemeBundleSpec {
        fonts: BundleFonts::default(),
        ..bundle.clone()
    };
    let serialized = serde_json::to_value(&empty_bundle).unwrap();
    assert!(serialized.get("fonts").is_none());

    // Heading and display fall back to bundle.fonts.interface when typography.faces leaves them Original,
    // but respect an explicit closed Face when typography.faces names one.
    let default_faces = Theme::original().typography.faces;
    assert_eq!(
        bundle
            .font_asset(FaceRole::Interface, default_faces)
            .map(|a| a.id.as_str()),
        Some("ui-font")
    );
    assert_eq!(
        bundle
            .font_asset(FaceRole::Heading, default_faces)
            .map(|a| a.id.as_str()),
        Some("ui-font")
    );
    assert_eq!(
        bundle
            .font_asset(FaceRole::Display, default_faces)
            .map(|a| a.id.as_str()),
        Some("ui-font")
    );
    assert_eq!(
        bundle
            .font_asset(FaceRole::Monospace, default_faces)
            .map(|a| a.id.as_str()),
        Some("mono-font")
    );
    let custom_heading = Faces {
        heading: Face::Orbitron,
        ..default_faces
    };
    assert!(bundle
        .font_asset(FaceRole::Heading, custom_heading)
        .is_none());
    assert_eq!(
        bundle
            .font_asset(FaceRole::Display, custom_heading)
            .map(|a| a.id.as_str()),
        Some("ui-font")
    );

    // Missing asset ID is refused.
    let mut missing = bundle.clone();
    missing.fonts.heading = Some("does-not-exist".into());
    assert_err_contains(missing.validate(), &["does-not-exist"]);

    // Non-Font asset ID is refused.
    let mut wrong_kind = bundle.clone();
    wrong_kind.fonts.display = Some("pic".into());
    assert_err_contains(wrong_kind.validate(), &["font"]);

    // Unknown field inside bundle.fonts is refused.
    let mut bad_json = serde_json::to_value(&bundle).unwrap();
    bad_json["fonts"]["serif"] = "ui-font".into();
    assert!(serde_json::from_value::<ThemeBundleSpec>(bad_json).is_err());
}

#[test]
fn theme_bundle_font_verifies_sha256_trust_budgets_trusted_surface_and_lru_cache() {
    use seeddesk_text::text_layout::fonts;

    let home = std::env::temp_dir().join(format!(
        "seeddesk-bundle-font-test-{}-{}",
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_dir_all(&home);
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let font_bytes = fonts::orbitron_bytes();
    let font_sha256 = bundle_assets::sha256_hex(font_bytes);
    let bundle_root = repository::bundle_dir(&home, "demo", "typed", commit);
    std::fs::create_dir_all(bundle_root.join("assets")).unwrap();
    seeddesk_atomic_file::write(bundle_root.join("assets/orbitron.ttf"), font_bytes).unwrap();

    let reference = repository::reference("demo", "typed").unwrap();
    let mut repo_theme = Theme::original();
    repo_theme.name = reference.clone();
    repo_theme.label = "Typed".into();
    repo_theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![BundleAsset {
            id: "ui-font".into(),
            kind: BundleAssetKind::Font,
            path: "assets/orbitron.ttf".into(),
            sha256: font_sha256.clone(),
            max_bytes: font_bytes.len() as u64,
        }],
        materials: Vec::new(),
        wasm: None,
        accent: None,
        background_image: None,
        fonts: BundleFonts {
            interface: Some("ui-font".into()),
            heading: None,
            display: None,
            monospace: None,
        },
    });
    repo_theme.validate().expect("repo theme with bundle font");

    let previous_available = repository::available();
    let previous_home = repository::bundle_home();
    let mut next_available = (*previous_available).clone();
    next_available.themes.push(repository::AvailableTheme {
        reference: reference.clone(),
        repository: Some("demo".into()),
        commit: Some(commit.into()),
        preview_owner: None,
        request: None,
        theme: Arc::new(repo_theme.clone()),
    });
    repository::adopt_available(Arc::new(next_available));
    repository::adopt_bundle_home(Some(home.clone()));

    // Published strips `bundle` yet still resolves the bundled font through the repository catalogue.
    let published = Published {
        accent: Accent::ORIGINAL,
        theme: repo_theme,
    };
    let read = Published::read(&published.to_bytes().unwrap()).unwrap();
    assert!(read.theme.bundle.is_none());

    let mut snap = Snapshot::default();
    snap.preferences.theme = ThemeName::new(&reference).unwrap();
    snap.theme = Some(Arc::new(read));
    adopt(snap.clone());

    let resolved =
        ThemeBundleFont::current(FaceRole::Interface).expect("resolves active bundled font");
    assert_eq!(resolved.asset_id, "ui-font");
    let loaded = current_bundle_face(FaceRole::Interface).expect("loads verified bundled face");
    assert_eq!(loaded.bytes(), font_bytes);
    // M1: Bundled font FaceId is domain-separated SHA-256 in the reserved 0xfe
    // namespace, mathematically disjoint from built-in/FNV-1a fonts::identity.
    assert!(seeddesk_text::text_layout::fonts::is_bundle_face_id(
        loaded.id()
    ));
    let builtin_id = seeddesk_text::text_layout::fonts::identity(font_bytes, 0);
    assert!(!seeddesk_text::text_layout::fonts::is_bundle_face_id(
        builtin_id
    ));
    assert_ne!(loaded.id(), builtin_id);
    // N3: Built-in family name ("Orbitron") is refused by family_name() so
    // bundled theme fonts cannot shadow built-in/system fontconfig families.
    assert_eq!(loaded.family_name(), None);
    assert_eq!(
        cached_bundle_face_by_id(loaded.id()).map(|f| f.id()),
        Some(loaded.id())
    );
    assert!(cached_bundle_face_by_id(builtin_id).is_none());
    // Heading falls back to interface bundled font; monospace does not.
    assert_eq!(current_bundle_face_id(FaceRole::Heading), Some(loaded.id()));
    assert!(current_bundle_face(FaceRole::Monospace).is_none());

    // Protected surfaces (TrustedSurface) MUST NEVER load custom theme fonts
    // or resolve cached bundle faces by ID.
    {
        let _guard = crate::appearance::TrustedSurface::enter();
        assert!(ThemeBundleFont::current(FaceRole::Interface).is_none());
        assert!(current_bundle_face(FaceRole::Interface).is_none());
        assert!(cached_bundle_face_by_id(loaded.id()).is_none());
    }
    assert_eq!(
        current_bundle_face_id(FaceRole::Interface),
        Some(loaded.id())
    );

    // Explicit user font override suppresses bundled font for that role.
    let mut overridden = snap;
    overridden.preferences.interface_font = crate::appearance::InterfaceFont::Serif;
    adopt(overridden);
    assert!(ThemeBundleFont::current(FaceRole::Interface).is_none());
    assert!(current_bundle_face(FaceRole::Interface).is_none());

    // SHA-256 mismatch is refused.
    let mut bad_sha = resolved.clone();
    bad_sha.sha256 = "0".repeat(64);
    assert_err_contains(bad_sha.read_bytes(Some(&home)), &["SHA-256"]);

    // WOFF2 magic is refused for bundle fonts even when SHA-256 matches.
    let woff2 = b"wOF2\x00\x01\x00\x00\x00\x00\x00\x20";
    seeddesk_atomic_file::write(bundle_root.join("assets/woff2.woff2"), woff2).unwrap();
    let bad_format = ThemeBundleFont {
        path: "assets/woff2.woff2".into(),
        sha256: bundle_assets::sha256_hex(woff2),
        max_bytes: woff2.len() as u64,
        ..resolved.clone()
    };
    assert_err_contains(bad_format.read_bytes(Some(&home)), &["WOFF"]);

    // Trust budget enforcement: STRICT_UNTRUSTED caps fonts at 4 MiB, whereas DEFAULT allows 8 MiB.
    let mut oversize_font = font_bytes.to_vec();
    oversize_font.resize(
        (AssetDecodeBudgets::STRICT_UNTRUSTED.max_font_bytes as usize) + 16,
        0,
    );
    seeddesk_atomic_file::write(bundle_root.join("assets/big.ttf"), &oversize_font).unwrap();
    let big_font = ThemeBundleFont {
        path: "assets/big.ttf".into(),
        sha256: bundle_assets::sha256_hex(&oversize_font),
        max_bytes: oversize_font.len() as u64,
        ..resolved.clone()
    };
    assert_err_contains(big_font.read_bytes(Some(&home)), &["4 MiB"]);

    // Runtime symlink refusal: internal file and directory symlinks inside the
    // bundle directory are refused even when they stay inside bundle_root.
    std::os::unix::fs::symlink(
        bundle_root.join("assets/custom.ttf"),
        bundle_root.join("assets/link.ttf"),
    )
    .unwrap();
    let linked_file = ThemeBundleFont {
        path: "assets/link.ttf".into(),
        ..resolved.clone()
    };
    assert_err_contains(linked_file.read_bytes(Some(&home)), &["symbolic link"]);
    std::os::unix::fs::symlink(bundle_root.join("assets"), bundle_root.join("assets-link"))
        .unwrap();
    let linked_dir = ThemeBundleFont {
        path: "assets-link/custom.ttf".into(),
        ..resolved.clone()
    };
    assert_err_contains(linked_dir.read_bytes(Some(&home)), &["symbolic link"]);

    // Font sanity: missing character map and extreme vertical line metrics are refused.
    let mut no_cmap = font_bytes.to_vec();
    let num_tables = u16::from_be_bytes([no_cmap[4], no_cmap[5]]) as usize;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        if &no_cmap[rec..rec + 4] == b"cmap" {
            no_cmap[rec..rec + 4].copy_from_slice(b"XXXX");
        }
    }
    assert_err_contains(
        bundle_assets::validate_bundle_font(&no_cmap, &AssetDecodeBudgets::DEFAULT),
        &["character map"],
    );

    let mut huge_metrics = font_bytes.to_vec();
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let tag = &huge_metrics[rec..rec + 4];
        let offset = u32::from_be_bytes([
            huge_metrics[rec + 8],
            huge_metrics[rec + 9],
            huge_metrics[rec + 10],
            huge_metrics[rec + 11],
        ]) as usize;
        let len = u32::from_be_bytes([
            huge_metrics[rec + 12],
            huge_metrics[rec + 13],
            huge_metrics[rec + 14],
            huge_metrics[rec + 15],
        ]) as usize;
        if tag == b"hhea" && len >= 10 {
            huge_metrics[offset + 4..offset + 6].copy_from_slice(&30_000_i16.to_be_bytes());
        } else if tag == b"OS/2" && len >= 78 {
            huge_metrics[offset + 68..offset + 70].copy_from_slice(&30_000_i16.to_be_bytes());
            huge_metrics[offset + 74..offset + 76].copy_from_slice(&30_000_u16.to_be_bytes());
        }
    }
    assert_err_contains(
        bundle_assets::validate_bundle_font(&huge_metrics, &AssetDecodeBudgets::DEFAULT),
        &["vertical line metrics"],
    );

    // Bounded LRU cache never grows past MAX_CACHED_BUNDLE_FONTS across many external themes.
    bundle_fonts::clear_bundle_font_cache();
    for index in 0..(MAX_CACHED_BUNDLE_FONTS + 5) {
        let mut distinct = font_bytes.to_vec();
        distinct.extend_from_slice(&(index as u32).to_le_bytes());
        let rel = format!("assets/f{index}.ttf");
        seeddesk_atomic_file::write(bundle_root.join(&rel), &distinct).unwrap();
        let entry = ThemeBundleFont {
            path: rel,
            sha256: bundle_assets::sha256_hex(&distinct),
            max_bytes: distinct.len() as u64,
            ..resolved.clone()
        };
        entry.load_face(Some(&home)).expect("loads distinct font");
    }
    assert!(bundle_fonts::cached_bundle_font_count() <= MAX_CACHED_BUNDLE_FONTS);

    // F1: Process-wide `repository::adopt_session_home` resolves materialized
    // repository fonts on every spawned thread even when `$HOME` is absent.
    let previous_session_home = repository::swap_session_home_for_test(None);
    repository::adopt_session_home(&home);
    let resolved_clone = resolved.clone();
    let expected_home = home.clone();
    let expected_sha = resolved.sha256.clone();
    std::thread::spawn(move || {
        // Fresh thread has no thread-local `adopt_bundle_home`; check without `$HOME`.
        let session_home = repository::bundle_home_without_env()
            .expect("process-wide session home is visible across threads without $HOME");
        assert_eq!(session_home, expected_home);
        let bytes = resolved_clone
            .read_bytes(Some(&session_home))
            .expect("loads verified bundle font using process-wide session home");
        assert_eq!(bundle_assets::sha256_hex(&bytes), expected_sha);
    })
    .join()
    .expect("cross-thread session-home check panicked");
    repository::swap_session_home_for_test(previous_session_home);

    adopt(Snapshot::default());
    repository::adopt_bundle_home(previous_home);
    repository::adopt_available(previous_available);
    let _ = std::fs::remove_dir_all(&home);
}

/// Paper's closing transition with its `effect_material` rewritten by `change`.
fn paper_closing_through(change: impl FnOnce(&mut serde_json::Value)) -> Result<Theme, String> {
    let mut written = serde_json::to_value(named("paper").unwrap()).unwrap();
    change(&mut written["motion"]["window_close"]["effect_material"]);
    Theme::parse(&written.to_string())
}

#[test]
fn a_transition_names_only_a_window_effect_of_its_own_bundle() {
    let refused = |change: fn(&mut serde_json::Value), fragment: &str| {
        let refusal = paper_closing_through(change).expect_err(fragment);
        assert!(refusal.contains(fragment), "{refusal}");
    };
    assert!(paper_closing_through(|_| {}).is_ok());
    refused(
        |material| material["id"] = "paper-lava".into(),
        "is not listed in bundle.materials",
    );
    refused(
        |material| material["id"] = "paper-desk-light".into(),
        "whose role is not window_effect",
    );
    refused(
        |material| material["id"] = "".into(),
        "name \"\" is invalid",
    );
    refused(
        |material| material["margin"] = serde_json::json!([0.0, 257.0, 0.0, 0.0]),
        "margin from 0 to 256",
    );
    refused(
        |material| material["margin"] = serde_json::json!([-1.0, 0.0, 0.0, 0.0]),
        "margin from 0 to 256",
    );
    refused(
        |material| material["uniforms"] = vec![1e9; 16].into(),
        "uniforms finite and within",
    );
    refused(
        |material| material["uniforms"] = vec![0.0; 15].into(),
        "could not be read",
    );
    refused(
        |material| material["origin_uniform"] = 15.into(),
        "origin_uniform from 0 to 14",
    );
    assert!(paper_closing_through(|material| material["hold_uniform"] = 13.into()).is_ok());
    refused(
        |material| material["hold_uniform"] = 16.into(),
        "hold_uniform from 0 to 15",
    );
    // Paper's fire is lit at the point its origin_uniform names, in uniforms 14 and 15.
    refused(
        |material| material["hold_uniform"] = 14.into(),
        "hold_uniform apart from the two origin_uniform fills",
    );
    refused(
        |material| material["hold_uniform"] = 15.into(),
        "hold_uniform apart from the two origin_uniform fills",
    );
    refused(
        |material| material["front"] = serde_json::json!({"shape": "ring", "at": [0.0, 9.0]}),
        "front from -4 to 4",
    );
    refused(
        |material| material["shader"] = "seeddesk:window/burn".into(),
        "unknown field",
    );

    // Menus and notifications stay outside what a window effect may draw.
    let mut written = serde_json::to_value(named("paper").unwrap()).unwrap();
    written["motion"]["menu_open"]["effect_material"] =
        written["motion"]["window_close"]["effect_material"].clone();
    let refusal = Theme::parse(&written.to_string()).expect_err("a menu is no window");
    assert!(refusal.contains("only a window's transitions"), "{refusal}");

    let mut unbundled = named("paper").unwrap();
    unbundled.bundle = None;
    let refusal = unbundled.validate().expect_err("nothing to name");
    assert!(refusal.contains("needs a theme bundle"), "{refusal}");
}

/// Every shipped transition that spawns particles along an effect front declares
/// `effect_material.front` directly in its bundle reference.
#[test]
fn every_shipped_front_consumer_declares_effect_material_front() {
    let mut checked = 0;
    for shipped in SHIPPED {
        let theme = named(shipped.name).unwrap();
        for (event, reveal) in [
            (particles::Event::WindowOpen, theme.motion.window_open),
            (particles::Event::WindowClose, theme.motion.window_close),
        ] {
            let needs_front = theme
                .particles
                .at(event)
                .iter()
                .any(|emitter| emitter.from == particles::Birthplace::Front);
            if needs_front {
                assert!(
                    reveal.and_then(|r| r.front()).is_some(),
                    "{} {:?} requires effect_material.front",
                    theme.name,
                    event
                );
                checked += 1;
            }
        }
    }
    assert!(
        checked >= 3,
        "shipped themes exercise effect_material.front"
    );
}
