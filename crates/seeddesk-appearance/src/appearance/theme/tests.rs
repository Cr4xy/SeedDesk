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
        skins: Skins::standard(),
        sounds: sounds::Sounds::original(),
        icons: Icons::ORIGINAL,
        motion: Motion::ORIGINAL,
        effect: None,
        daylight: Default::default(),
        desktop_print: None,
        dimensions: None,
        flow_print: None,
        living_background: None,
        wave_field: None,
        optics: None,
        flock: None,
        granular: None,
        inlay: None,
        route: None,
        puppet: None,
        braid: None,
        photogram: None,
        contours: None,
        growth: None,
        magnetism: None,
        strings: None,
        kinegram: None,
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
fn files_and_published_themes_accept_only_one_desktop_background() {
    // Keep only the background values for later pairs. An array of full
    // published themes would grow the test's stack with the catalogue.
    let mut earlier: Vec<(&str, serde_json::Value)> = Vec::new();
    for (name, key) in [
        ("kohaku", "desktop_print"),
        ("paper", "living_background"),
        ("tidepool", "wave_field"),
        ("letterpress", "flow_print"),
        ("night-freight", "route"),
        ("drafting-room", "dimensions"),
        ("lantern-theatre", "puppet"),
        ("spectrum", "optics"),
        ("bobbin", "braid"),
        ("cyanotype", "photogram"),
        ("archipelago", "contours"),
        ("orangery", "growth"),
        ("lodestone", "magnetism"),
        ("soundboard", "strings"),
        ("murmuration", "flock"),
        ("hourglass", "granular"),
        ("marquetry", "inlay"),
    ] {
        let theme = named(name).unwrap();
        let document = serde_json::to_value(&theme).unwrap();
        assert!(!document[key].is_null(), "{name} must exercise {key}");
        let published = Published {
            theme,
            accent: Accent::ORIGINAL,
        };
        let read = Published::read(&published.to_bytes().unwrap()).unwrap();
        assert_eq!(
            serde_json::to_value(read.theme).unwrap()[key],
            document[key]
        );
        // A reader can have its own copy of the same named theme. It must
        // never restore a missing or unreadable background from that copy.
        for malformed in [false, true] {
            let read = mutate_published(&published, |doc| {
                if malformed {
                    doc["theme"][key] = false.into();
                } else {
                    doc["theme"].as_object_mut().unwrap().remove(key);
                }
            })
            .unwrap();
            assert!(
                serde_json::to_value(read.theme).unwrap()[key].is_null(),
                "inherited {key} from {name}"
            );
        }
        for &(second, ref value) in &earlier {
            let mut pair = document.clone();
            pair[second] = value.clone();
            assert!(
                Theme::parse(&pair.to_string()).is_err(),
                "{key} with {second}"
            );
            let result = mutate_published(&published, |doc| doc["theme"] = pair);
            assert!(result.is_err(), "published {key} with {second}");
        }
        earlier.push((key, document[key].clone()));
    }
}

#[test]
fn wave_fields_are_bounded_exclusive_and_optional_for_older_readers() {
    use crate::appearance::living_background::WaveField;
    let mut theme = named("paper").unwrap();
    theme.wave_field = Some(WaveField {
        crest: Color::rgb(200, 213, 223),
        swell: Color::rgb(122, 140, 162),
        trough: Color::BLACK,
        speed: 60.,
        damping: 1.,
        displacement: 0.1,
    });
    assert_err_contains(Theme::parse(&written(&theme)), &["wave field on its own"]);
    let mut original = Theme::original();
    original.wave_field = theme.wave_field;
    assert_err_contains(
        Theme::parse(&written(&original)),
        &["Original has no wave field"],
    );
    theme.living_background = None;
    theme.daylight = Default::default();
    assert_eq!(Theme::parse(&written(&theme)).unwrap(), theme);
    let published = Published {
        theme,
        accent: Accent::ORIGINAL,
    };
    assert_eq!(
        Published::read(&published.to_bytes().unwrap()).unwrap(),
        published
    );
    for (key, bad) in [
        ("speed", 61.into()),
        ("damping", 0.into()),
        ("displacement", 2.into()),
        ("swell", "#12345677".into()),
        ("unknown", true.into()),
    ] {
        let mut invalid = serde_json::to_value(&published.theme).unwrap();
        invalid["wave_field"][key] = bad;
        assert!(Theme::parse(&serde_json::to_string(&invalid).unwrap()).is_err());
        let read = mutate_published(&published, |document| document["theme"] = invalid).unwrap();
        assert_eq!(read.theme.wave_field, None);
    }
}

#[test]
fn a_desktop_print_round_trips_and_an_unknown_one_leaves_the_colour() {
    let theme = named("kohaku").unwrap();
    let published = Published {
        theme: theme.clone(),
        accent: Accent::ORIGINAL,
    };
    let read = Published::read(&published.to_bytes().unwrap()).unwrap();
    assert_eq!(read.theme.desktop_print, Some(DesktopPrint::Koi));
    let newer = mutate_published(&published, |document| {
        document["theme"]["desktop_print"] = "another-print".into();
    })
    .unwrap();
    assert_eq!(newer.theme.desktop_print, None);
    let mut both = theme;
    both.living_background = named("paper").unwrap().living_background;
    assert_err_contains(
        Theme::parse(&written(&both)),
        &["either a desktop print or a living background"],
    );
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
fn routes_accept_only_bounded_data_and_publish_without_inheriting_a_route() {
    let mut theme = named("night-freight").unwrap();
    let mut original = Theme::original();
    original.route = theme.route.clone();
    assert!(Theme::parse(&written(&original)).is_err());
    for name in ["paper", "tidepool", "kohaku", "letterpress"] {
        let mut other = named(name).unwrap();
        other.route = theme.route.clone();
        assert!(Theme::parse(&written(&other)).is_err());
    }
    let spec = theme.route.as_mut().unwrap();
    spec.level = 75;
    spec.spacing = 48;
    spec.speed = 144;
    spec.cars = vec![route::Car::Coach; 6];
    assert_eq!(Theme::parse(&written(&theme)).unwrap(), theme);
    let published = Published {
        theme,
        accent: Accent::ORIGINAL,
    };
    assert_eq!(
        Published::read(&published.to_bytes().unwrap()).unwrap(),
        published
    );
    for (key, bad) in [
        ("level", 39.into()),
        ("speed", 145.into()),
        ("spacing", 47.into()),
        ("cars", serde_json::json!([])),
        ("cars", serde_json::json!(vec!["van"; 7])),
        ("cars", serde_json::json!(["other"])),
        ("code", "x".into()),
        ("text", "y".into()),
        ("colours", serde_json::json!(vec!["#123456ef"; 8])),
    ] {
        let mut invalid = serde_json::to_value(&published.theme).unwrap();
        invalid["route"][key] = bad;
        assert!(Theme::parse(&invalid.to_string()).is_err());
        let read = mutate_published(&published, |doc| doc["theme"] = invalid).unwrap();
        assert!(read.theme.route.is_none());
    }
    let read = mutate_published(&published, |doc| {
        doc["theme"].as_object_mut().unwrap().remove("route");
    })
    .unwrap();
    assert!(read.theme.route.is_none());
}

#[test]
fn puppets_are_bounded_exclusive_and_never_inherited() {
    let theme = named("lantern-theatre").unwrap();
    for name in [
        ORIGINAL_NAME,
        "paper",
        "tidepool",
        "kohaku",
        "letterpress",
        "night-freight",
        "vitrail",
    ] {
        let mut other = named(name).unwrap();
        other.puppet = theme.puppet;
        assert!(Theme::parse(&written(&other)).is_err(), "{name}");
    }
    let published = Published {
        theme,
        accent: Accent::ORIGINAL,
    };
    assert_eq!(
        Published::read(&published.to_bytes().unwrap()).unwrap(),
        published
    );
    for (path, invalid) in [
        ("/reach/links", serde_json::json!([12, 76])),
        ("/leg/links", serde_json::json!([80, 90, 64])),
        ("/leg/links", serde_json::json!([80, 91])),
        ("/reach/flexion", serde_json::json!([100, 5])),
        ("/leg/flexion", serde_json::json!([4, 110])),
        ("/leg/bend", "automatic".into()),
        ("/step_ms", 299.into()),
        ("/response_ms", 301.into()),
        ("/lift", 25.into()),
        ("/stride", 77.into()),
        ("/colours/4", "#123456fe".into()),
        (
            "/reach",
            serde_json::json!({"links":[73, 65], "flexion":[12,140], "bend":"left","script":"no"}),
        ),
    ] {
        let mut value = serde_json::to_value(&published.theme).unwrap();
        *value["puppet"].pointer_mut(path).unwrap() = invalid;
        assert!(Theme::parse(&value.to_string()).is_err(), "{path}");
        let read = mutate_published(&published, |doc| doc["theme"] = value).unwrap();
        assert!(read.theme.puppet.is_none());
    }
    for extra in [true, false] {
        let read = mutate_published(&published, |doc| {
            if extra {
                doc["theme"]["puppet"]["code"] = "x".into();
            } else {
                doc["theme"].as_object_mut().unwrap().remove("puppet");
            }
        })
        .unwrap();
        assert!(read.theme.puppet.is_none());
    }
}

#[test]
fn optics_is_bounded_exclusive_and_never_inherited_from_the_catalogue() {
    let theme = named("spectrum").unwrap();
    for name in [
        "original",
        "night-freight",
        "tidepool",
        "kohaku",
        "letterpress",
        "paper",
        "vitrail",
    ] {
        let mut other = named(name).unwrap();
        other.optics = theme.optics;
        assert!(Theme::parse(&written(&other)).is_err(), "{name}");
    }
    let mut other = theme.clone();
    let lens = other.optics.as_mut().unwrap();
    lens.centre = [520, 650];
    lens.height = 160;
    lens.rise = 35;
    lens.apex = 44;
    lens.red_index = 1350;
    lens.dispersion = 20;
    lens.bounces = 3;
    assert_eq!(Theme::parse(&written(&other)).unwrap(), other);
    let published = Published {
        theme,
        accent: Accent::ORIGINAL,
    };
    assert_eq!(
        Published::read(&published.to_bytes().unwrap()).unwrap(),
        published
    );
    for (key, bad) in [
        ("centre", serde_json::json!([219, 500])),
        ("centre", serde_json::json!([260, 651])),
        ("height", 361.into()),
        ("rise", 14.into()),
        ("apex", 69.into()),
        ("red_index", 1349.into()),
        ("dispersion", 161.into()),
        ("bounces", 4.into()),
        ("bounces", 0.into()),
        ("height", 200.5.into()),
        ("shader", "code".into()),
        ("colours", serde_json::json!(vec!["#ffffff80"; 5])),
    ] {
        let mut invalid = serde_json::to_value(&published.theme).unwrap();
        invalid["optics"][key] = bad;
        assert!(Theme::parse(&invalid.to_string()).is_err(), "{key}");
        let read = mutate_published(&published, |doc| doc["theme"] = invalid).unwrap();
        assert!(read.theme.optics.is_none());
    }
    let read = mutate_published(&published, |doc| {
        doc["theme"].as_object_mut().unwrap().remove("optics");
    })
    .unwrap();
    assert!(read.theme.optics.is_none());
}

#[test]
fn strings_require_a_valid_explicit_instrument() {
    let theme = named("soundboard").unwrap();
    for name in [ORIGINAL_NAME, "vitrail"] {
        let mut other = named(name).unwrap();
        other.strings.clone_from(&theme.strings);
        assert!(Theme::parse(&written(&other)).is_err());
    }
    let published = Published {
        theme,
        accent: Accent::ORIGINAL,
    };
    for (key, invalid) in [
        ("tuning", serde_json::json!([40, 47])),
        (
            "tuning",
            serde_json::json!([42, 43, 44, 45, 46, 47, 48, 49, 50]),
        ),
        ("tuning", serde_json::json!([42, 43, 42])),
        ("tuning", serde_json::json!([39, 48, 55])),
        ("tuning", serde_json::json!([65, 70, 77])),
        ("damping", 2.into()),
        ("damping", 10.into()),
        ("gain", 17.into()),
        ("gain", 0.5.into()),
        ("material", "nylon".into()),
        ("code", "custom".into()),
        ("colours", serde_json::json!(vec!["#000000fe"; 8])),
    ] {
        let mut value = serde_json::to_value(&published.theme).unwrap();
        value["strings"][key] = invalid;
        assert!(Theme::parse(&value.to_string()).is_err(), "{key}");
        let read = mutate_published(&published, |doc| doc["theme"] = value).unwrap();
        assert!(read.theme.strings.is_none(), "{key}");
    }
    let read = mutate_published(&published, |doc| {
        doc["theme"].as_object_mut().unwrap().remove("strings");
    })
    .unwrap();
    assert!(read.theme.strings.is_none());
}

#[test]
fn growth_requires_a_complete_bounded_tree_without_a_bundle() {
    let theme = named("orangery").unwrap();
    for name in [ORIGINAL_NAME, "vitrail"] {
        let mut other = named(name).unwrap();
        other.growth = theme.growth;
        assert!(Theme::parse(&written(&other)).is_err());
    }
    let published = Published {
        theme,
        accent: Accent::ORIGINAL,
    };
    for (key, bad) in [
        ("internode", 39.into()),
        ("internode", 73.into()),
        ("spread", 14.into()),
        ("spread", 66.into()),
        ("fork_every", 1.into()),
        ("fork_every", 6.into()),
        ("leaders", 0.into()),
        ("leaders", 4.into()),
        ("depth", 3.into()),
        ("depth", 11.into()),
        ("step_ms", 759.into()),
        ("step_ms", 2201.into()),
        ("step_ms", 910.5.into()),
        ("path", "custom".into()),
        ("colours", serde_json::json!(vec!["#000000"; 9])),
        ("colours", serde_json::json!(vec!["#000000fe"; 8])),
    ] {
        let mut value = serde_json::to_value(&published.theme).unwrap();
        value["growth"][key] = bad;
        assert!(Theme::parse(&value.to_string()).is_err(), "{key}");
        let read = mutate_published(&published, |doc| doc["theme"] = value).unwrap();
        assert!(read.theme.growth.is_none(), "{key}");
    }
}
