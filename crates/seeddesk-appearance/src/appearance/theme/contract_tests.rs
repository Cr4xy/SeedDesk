//! The theme file format, the preference that chooses a theme, the theme the
//! generation publishes, and what an application draws when any of them is
//! missing or unknown to it.

use super::super::{adopt, Preferences, Snapshot};
use super::tests::{assert_err_contains, choosing, mutate_published, AdoptedAppearance};
use super::*;
use serde_json::{json, Value};

fn original_written() -> Value {
    serde_json::from_str(SHIPPED[0].file).expect("Original's file is JSON")
}

fn parent_object<'a>(root: &'a mut Value, path: &[&str]) -> &'a mut serde_json::Map<String, Value> {
    path.iter()
        .fold(root, |value, key| &mut value[*key])
        .as_object_mut()
        .expect("an object")
}

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn uncreated(prefix: &str, line: u32) -> Self {
        Self(std::env::temp_dir().join(format!("{prefix}-{}-{line}", std::process::id())))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A theme this build does not ship, as a newer generation would publish it:
/// Original with its panel and shell text recoloured.
fn published_neon() -> Published {
    let mut theme = Theme::original();
    theme.name = "neon".to_owned();
    theme.label = "Neon".to_owned();
    theme.palette.shell.panel = Color::rgb(1, 40, 60);
    theme.palette.shell.text = Color::rgb(120, 255, 240);
    Published {
        accent: Accent::ORIGINAL,
        theme,
    }
}

fn neon_snapshot(neon: Published) -> Snapshot {
    Snapshot {
        theme: Some(Arc::new(neon)),
        ..choosing("neon")
    }
}

#[test]
fn every_shipped_theme_is_a_file_read_under_its_own_name() {
    assert_eq!(SHIPPED[0].name, ORIGINAL_NAME, "Original ships first");
    for (index, shipped) in SHIPPED.iter().enumerate() {
        assert!(is_file_name(shipped.name), "{:?}", shipped.name);
        assert!(
            SHIPPED[..index]
                .iter()
                .all(|earlier| earlier.name != shipped.name),
            "{} ships twice",
            shipped.name
        );
        let theme = Theme::parse(shipped.file).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(theme.name, shipped.name);
        assert_eq!(named(shipped.name), Some(theme));
        assert!(ThemeName::new(shipped.name).expect("a name").is_shipped());
    }
    assert_eq!(named("neon"), None);
}

#[test]
fn a_theme_file_missing_a_role_is_refused_like_one_naming_a_role_nobody_knows() {
    let read = |written: &Value| Theme::parse(&written.to_string());
    assert!(read(&original_written()).is_ok());
    for path in [
        &["palette", "shell", "panel"][..],
        &["palette", "mutator", "card", "fill"],
        &["typography", "faces", "interface"],
        &["spacing", "shell", "bar_height"],
        &["accent", "focus"],
        &["keeps_own_accent"],
        &["schema"],
        &["motion"],
        &["motion", "hover"],
        &["motion", "menu_button", "rise", "easing"],
    ] {
        let mut written = original_written();
        let (last, parents) = path.split_last().expect("a path");
        parent_object(&mut written, parents)
            .remove(*last)
            .expect("Original writes it");
        assert!(read(&written).is_err(), "{path:?} left out is refused");
    }
}

/// A theme file written before Task Manager's graph colours were roles still loads, with colours
/// that read on its own grounds whichever scheme it has.
#[test]
fn a_theme_file_without_graph_colours_gets_ones_that_read_on_its_grounds() {
    let strip = |written: &mut Value| {
        let widgets = parent_object(written, &["palette", "widgets"]);
        for role in super::widgets::MAY_BE_LEFT_OUT {
            widgets.remove(role).expect("every shipped theme writes it");
        }
    };
    for shipped in SHIPPED {
        let mut written: Value = serde_json::from_str(shipped.file).expect("a theme is JSON");
        strip(&mut written);
        let theme = Theme::parse(&written.to_string()).unwrap_or_else(|error| panic!("{error}"));
        let widgets = &theme.palette.widgets;
        let contrast = |ink: Color, ground: Color| {
            crate::appearance::contrast_ratio(ink.rgb_channels(), ground.rgb_channels())
        };
        let (graph, window) = (
            widgets.app_task_manager_graph_background,
            widgets.shared_background,
        );
        assert!(contrast(widgets.app_task_manager_graph_line, graph) >= 3.0);
        for ink in [
            widgets.app_task_manager_network_receive,
            widgets.app_task_manager_network_send,
        ] {
            assert!(contrast(ink, graph) >= 3.0, "{}", shipped.name);
            assert!(contrast(ink, window) >= 4.5, "{}", shipped.name);
        }
        assert_eq!(
            super::readability::high_contrast_problems(&theme),
            Vec::<String>::new()
        );
    }

    // A light window may keep the classic near-black graph.
    let mut mixed: Value = serde_json::from_str(
        SHIPPED
            .iter()
            .find(|theme| theme.name == "paper")
            .expect("Paper ships")
            .file,
    )
    .expect("a theme is JSON");
    strip(&mut mixed);
    mixed["palette"]["widgets"]["app_task_manager_graph_background"] = json!("#081209");
    mixed["palette"]["widgets"]["app_task_manager_network_send"] = json!("#123456");
    let widgets = Theme::parse(&mixed.to_string())
        .expect("a theme")
        .palette
        .widgets;
    let original = Theme::original().palette.widgets;
    assert_eq!(
        widgets.app_task_manager_graph_line,
        original.app_task_manager_graph_line
    );
    assert_ne!(
        widgets.app_task_manager_network_receive, original.app_task_manager_network_receive,
        "the received reading is also text on the light window"
    );
    assert_eq!(
        widgets.app_task_manager_network_send,
        Color::rgb(0x12, 0x34, 0x56),
        "a role the file does write is kept"
    );
}

/// An older SeedDesk publishes a theme this build does not ship without the graph colours: they
/// follow the published grounds, never Original's.
#[test]
fn a_published_unknown_theme_without_graph_colours_gets_ones_for_its_own_grounds() {
    let mut neon = published_neon();
    let paper = named("paper").expect("Paper ships").palette.widgets;
    neon.theme.palette.widgets = paper;
    let read = mutate_published(&neon, |older| {
        let widgets = parent_object(older, &["theme", "palette", "widgets"]);
        for role in super::widgets::MAY_BE_LEFT_OUT {
            widgets.remove(role);
        }
    })
    .expect("still drawn");
    let widgets = &read.theme.palette.widgets;
    assert!(
        crate::appearance::contrast_ratio(
            widgets.app_task_manager_network_receive.rgb_channels(),
            widgets.shared_background.rgb_channels(),
        ) >= 4.5
    );
}

/// A theme this build does not ship keeps the graph colours and pointer decorations it was published
/// with, and goes without a decoration written in a form this build cannot read.
#[test]
fn a_published_unknown_theme_keeps_its_own_graph_colours_and_pointer_decorations() {
    let decorated = SHIPPED
        .iter()
        .filter_map(|shipped| named(shipped.name))
        .find(|theme| {
            let pointer = &theme.icons.pointer;
            pointer.click.is_some() && pointer.trail.is_some() && pointer.reticle.is_some()
        })
        .expect("a shipped theme decorates its pointer");
    let mut neon = published_neon();
    neon.theme.icons = decorated.icons;
    neon.theme.palette.widgets.app_task_manager_graph_line = Color::rgb(0x12, 0x34, 0x56);
    assert_eq!(mutate_published(&neon, |_| {}), Ok(neon.clone()));

    let read = mutate_published(&neon, |newer| {
        parent_object(newer, &["theme", "icons", "pointer", "click"])
            .insert("sparkle".into(), json!(1));
    });
    neon.theme.icons.pointer.click = None;
    assert_eq!(read, Ok(neon), "the rest is still drawn");
}

#[test]
fn a_theme_file_of_another_format_or_naming_an_unbundled_face_is_refused() {
    for (path, value, refusal) in [
        (&["schema"][..], json!(2), "another SeedDesk version"),
        (&["name"], json!("Neon Lights"), "not a theme name"),
        (&["label"], json!(" "), "needs a label"),
        (
            &["typography", "faces", "interface"],
            json!("comic-sans"),
            "its interface face is not a bundled proportional face",
        ),
        (
            &["typography", "faces", "heading"],
            json!("comic-sans"),
            "its heading face is not a bundled proportional face",
        ),
        (
            &["typography", "faces", "display"],
            json!("comic-sans"),
            "its display face is not a bundled proportional face",
        ),
        (
            &["typography", "faces", "monospace"],
            json!("dejavu-serif"),
            "its monospace face is not a bundled monospace face",
        ),
        (
            &["typography", "faces", "monospace"],
            json!("orbitron"),
            "name one of original, dejavu-sans-mono, dejavu-sans-mono-bold, jetbrains-mono",
        ),
    ] {
        let mut written = original_written();
        let (last, parents) = path.split_last().expect("a path");
        parent_object(&mut written, parents).insert((*last).to_owned(), value);
        assert_err_contains(Theme::parse(&written.to_string()), &[refusal]);
    }
}

#[test]
fn a_profile_keeping_original_writes_no_theme_and_one_from_before_themes_reads_as_original() {
    let plain = serde_json::to_string(&Preferences::default()).expect("written");
    assert!(!plain.contains("theme"), "{plain}");
    let read: Preferences = serde_json::from_str(&plain).expect("read back");
    assert!(read.theme.is_original());
    let chosen = Preferences {
        theme: ThemeName::new("neon").expect("a name"),
        ..Preferences::default()
    };
    let written = serde_json::to_string(&chosen).expect("written");
    assert!(written.contains("\"theme\":\"neon\""), "{written}");
    assert_eq!(
        serde_json::from_str::<Preferences>(&written).expect("read back"),
        chosen
    );
    for refused in ["\"\"", "\"a\\u0007b\"", &format!("\"{}\"", "x".repeat(65))] {
        let written = format!("{{\"theme\":{refused}}}");
        let mut profile: Value = serde_json::to_value(Preferences::default()).expect("written");
        profile["theme"] = serde_json::from_str::<Value>(&written).expect("json")["theme"].clone();
        assert!(
            serde_json::from_value::<Preferences>(profile).is_err(),
            "{refused} is no theme name"
        );
    }
}

#[test]
fn with_no_appearance_directory_at_all_an_application_draws_its_compiled_in_original() {
    let missing = TempDir::uncreated("seeddesk-no-appearance", line!());
    let store = super::super::Store::new(missing.0.clone());
    let snapshot = store.load().expect("a missing folder is Original");
    assert_eq!(snapshot, Snapshot::default());
    assert!(snapshot.warnings().is_empty());
    assert!(!missing.0.exists(), "reading creates nothing");
    let _guard = AdoptedAppearance::adopt(snapshot);
    assert_eq!(*current(), Theme::original());
    assert_eq!(
        current().palette.widgets.shared_background,
        widgets::WidgetPalette::ORIGINAL.shared_background
    );
}

#[test]
fn a_theme_name_this_build_does_not_know_draws_original() {
    let _guard = AdoptedAppearance::adopt(choosing("neon"));
    assert_eq!(*current(), Theme::original());
}

#[test]
fn a_saved_theme_a_later_seeddesk_dropped_draws_original_with_a_warning_and_never_refuses_the_profile(
) {
    let directory = TempDir::uncreated("seeddesk-dropped-theme", line!());
    let store = super::super::Store::new(directory.0.clone());
    store.prepare().expect("a folder");
    let mut profile = serde_json::to_value(Snapshot::default()).expect("written");
    profile["preferences"]["theme"] = json!("retired-neon");
    seeddesk_atomic_file::write(store.path(), profile.to_string()).expect("written");
    let snapshot = store
        .load()
        .expect("a dropped theme never refuses the profile");
    assert_eq!(snapshot.preferences.theme.as_str(), "retired-neon");
    let warnings = snapshot.warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("retired-neon") && warnings[0].contains("Original"));
    assert_eq!(
        Theme::chosen(&snapshot.preferences, snapshot.theme.as_deref()),
        Theme::original()
    );
}

#[test]
fn a_published_theme_is_drawn_only_while_it_describes_the_choice() {
    let neon = published_neon();
    let chooses = choosing("neon");
    assert!(neon.describes(&chooses.preferences));
    assert_eq!(
        Theme::chosen(&chooses.preferences, Some(&neon)),
        neon.theme,
        "an application without the theme draws the published values"
    );
    for stale in [
        Preferences::default(),
        Preferences {
            accent: Accent::from_rgb([90, 200, 183]),
            ..chooses.preferences.clone()
        },
    ] {
        assert!(!neon.describes(&stale));
        assert_eq!(
            Theme::chosen(&stale, Some(&neon)).name,
            ORIGINAL_NAME,
            "a document left behind is passed over"
        );
    }
    let _guard = AdoptedAppearance::adopt(neon_snapshot(neon));
    assert_eq!(current().palette.shell.panel, Color::rgb(1, 40, 60));
}

#[test]
fn a_published_theme_is_read_whichever_seeddesk_wrote_it() {
    let neon = published_neon();
    let bytes = neon.to_bytes().expect("written");
    assert_eq!(Published::read(&bytes).expect("read back"), neon);

    // Forward/partial-compat: unknown roles/faces from a newer SeedDesk are skipped, known ones are
    // adopted, and omitted roles fall back to this build's defaults.
    let read = mutate_published(&neon, |newer| {
        newer["theme"]["palette"]["shell"]["hologram_glow"] = json!("#00ffcc");
        newer["theme"]["blur"] = json!({"radius": 4});
        newer["theme"]["typography"]["faces"]["interface"] = json!("hologram-sans");
        newer["theme"]["typography"]["faces"]["display"] = json!("hologram-numerals");
        newer["theme"]["schema"] = json!(2);
        parent_object(newer, &["theme", "palette", "shell"]).remove("menu");
    })
    .expect("still drawn");
    assert_eq!(read.theme.palette.shell.panel, Color::rgb(1, 40, 60));
    assert_eq!(
        read.theme.palette.shell.menu,
        Theme::original().palette.shell.menu
    );
    assert_eq!(read.theme.typography.faces.interface, Face::Original);
    assert_eq!(read.theme.typography.faces.display, Face::Original);
    assert_eq!(read.theme.schema, FILE_SCHEMA);

    // An older SeedDesk wrote no heading or display face: they are kept as
    // this build's copy of the theme draws them.
    let read = mutate_published(&neon, |older| {
        let faces = parent_object(older, &["theme", "typography", "faces"]);
        faces.remove("heading");
        faces.remove("display");
    })
    .expect("still drawn");
    assert_eq!(read.theme.typography.faces, Faces::ORIGINAL);

    assert!(mutate_published(&neon, |doc| doc["schema"] = json!(PUBLISHED_SCHEMA + 1)).is_err());
    assert!(Published::read(b"{").is_err());
    assert!(mutate_published(&neon, |doc| doc["theme"]["name"] = json!("Not A Name")).is_err());
}

/// No theme may opt out of accessibility bounds: accessibility_opt_outs is rejected in theme files
/// as an unknown field, ignored in published documents, and flash limits always apply.
#[test]
fn no_theme_opts_out_of_the_flash_bounds() {
    let mut written = serde_json::to_value(Theme::original()).expect("written");
    assert!(written.get("accessibility_opt_outs").is_none());
    written["accessibility_opt_outs"] = json!({ "flashing": true });
    assert_err_contains(
        Theme::parse(&written.to_string()),
        &["accessibility_opt_outs"],
    );

    let neon = published_neon();
    assert_eq!(
        mutate_published(&neon, |earlier| {
            earlier["theme"]["accessibility_opt_outs"] =
                json!({ "contrast": true, "flashing": true });
        })
        .expect("still drawn"),
        neon
    );

    // A flash faster than three times a second is refused, whatever the
    // document names.
    let mut fast = published_neon();
    fast.theme.motion.attention = Some(motion::Flash {
        flashes: 7,
        half_ms: 100,
    });
    assert_err_contains(fast.theme.validate(), &["attention flash"]);
    assert!(mutate_published(&neon, |written| {
        written["theme"]["motion"]["attention"] = json!({ "flashes": 7, "half_ms": 100 });
        written["theme"]["accessibility_opt_outs"] = json!({ "flashing": true });
    })
    .is_err());
}

#[test]
fn a_chosen_theme_takes_the_person_s_accent_unless_it_keeps_its_own() {
    let accent = Accent::from_rgb([184, 157, 246]);
    let followed = Theme::original().resolved(accent);
    assert_eq!(followed.accent, AccentRoles::chosen([184, 157, 246]));
    let mut kept = Theme::original();
    kept.keeps_own_accent = true;
    kept.accent.focus = Some(Color::rgb(255, 120, 0));
    let resolved = kept.clone().resolved(accent);
    assert_eq!(resolved.accent, kept.accent, "its own accent stands");
    assert_eq!(
        resolved.palette.shell.focus_border,
        Color::rgb(255, 120, 0),
        "and every focus role takes it"
    );
    assert_eq!(
        resolved.palette.shell.seed,
        Theme::original().palette.shell.seed,
        "a role it leaves unset keeps its surface's own"
    );
}

#[test]
fn a_person_keeping_the_original_fonts_gets_the_theme_s_faces_and_an_explicit_choice_wins() {
    use super::super::{interface_font, monospace_font, InterfaceFont, MonospaceFont};
    let mut serif = published_neon();
    serif.theme.typography.faces = Faces {
        interface: Face::DejavuSerif,
        heading: Face::Original,
        display: Face::Original,
        monospace: Face::DejavuSansMonoBold,
    };
    let _guard = AdoptedAppearance::guard();
    let snapshot = neon_snapshot(serif);
    assert_eq!(snapshot.interface_font(), InterfaceFont::Serif);
    assert_eq!(snapshot.monospace_font(), MonospaceFont::Bold);
    adopt(snapshot.clone());
    assert_eq!(interface_font(), InterfaceFont::Serif);
    assert_eq!(monospace_font(), MonospaceFont::Bold);
    let mut explicit = snapshot;
    explicit.preferences.interface_font = InterfaceFont::Sans;
    assert_eq!(explicit.interface_font(), InterfaceFont::Sans);
    adopt(explicit);
    assert_eq!(interface_font(), InterfaceFont::Sans);
    adopt(Snapshot::default());
    assert_eq!(interface_font(), InterfaceFont::Original);
    assert_eq!(monospace_font(), MonospaceFont::Regular);
}

#[test]
fn headings_and_numerals_take_the_interface_face_unless_the_theme_names_their_own() {
    use super::super::{face, InterfaceFont, MonospaceFont};
    let faces = Faces {
        interface: Face::SpaceGrotesk,
        heading: Face::Orbitron,
        display: Face::Original,
        monospace: Face::JetbrainsMono,
    };
    let kept = |role| faces.chosen(role, InterfaceFont::Original, MonospaceFont::Regular);
    assert_eq!(kept(FaceRole::Interface), Face::SpaceGrotesk);
    assert_eq!(kept(FaceRole::Heading), Face::Orbitron);
    assert_eq!(kept(FaceRole::Display), Face::SpaceGrotesk);
    assert_eq!(kept(FaceRole::Monospace), Face::JetbrainsMono);
    for role in FaceRole::ALL {
        assert_eq!(
            Faces::ORIGINAL.chosen(role, InterfaceFont::Original, MonospaceFont::Regular),
            Face::Original,
            "Original leaves every {role:?} text to its surface"
        );
    }

    // A face the person chose for every window wins for headings and
    // numerals as well, and a monospace face they chose wins for code.
    for (chosen, expected) in [
        (InterfaceFont::Sans, Face::DejavuSans),
        (InterfaceFont::Serif, Face::DejavuSerif),
    ] {
        for role in [FaceRole::Interface, FaceRole::Heading, FaceRole::Display] {
            assert_eq!(faces.chosen(role, chosen, MonospaceFont::Regular), expected);
        }
        assert_eq!(
            faces.chosen(FaceRole::Monospace, chosen, MonospaceFont::Regular),
            Face::JetbrainsMono
        );
    }
    assert_eq!(
        faces.chosen(
            FaceRole::Monospace,
            InterfaceFont::Original,
            MonospaceFont::Bold
        ),
        Face::DejavuSansMonoBold
    );

    let mut themed = published_neon();
    themed.theme.typography.faces = faces;
    let snapshot = neon_snapshot(themed);
    assert_eq!(snapshot.face(FaceRole::Heading), Face::Orbitron);
    let _guard = AdoptedAppearance::adopt(snapshot);
    assert_eq!(face(FaceRole::Display), Face::SpaceGrotesk);
    assert_eq!(face(FaceRole::Monospace), Face::JetbrainsMono);
    adopt(Snapshot::default());
    assert_eq!(face(FaceRole::Heading), Face::Original);
}

#[test]
fn every_bundled_face_is_a_surface_s_own_or_compiled_in_for_its_kind() {
    let own = [Face::Original, Face::DejavuSans, Face::DejavuSansMono];
    for face in Face::BUNDLED {
        let written = serde_json::to_value(face).expect("written");
        assert_eq!(serde_json::from_value::<Face>(written).ok(), Some(face));
        let (proportional, monospace) = (face.proportional_bytes(), face.monospace_bytes());
        if own.contains(&face) {
            assert_eq!(
                (proportional, monospace, face.drawn_index()),
                (None, None, None),
                "{face:?} is each surface's own"
            );
            continue;
        }
        let (bytes, other) = if face.is_monospace() {
            (monospace, proportional)
        } else {
            (proportional, monospace)
        };
        assert_eq!(other, None, "{face:?} is compiled in for its own kind only");
        let bytes = bytes.unwrap_or_else(|| panic!("{face:?} is compiled in"));
        let signature: &[u8; 4] = bytes[..4].try_into().expect("a font header");
        assert!(
            [b"\0\x01\0\0", b"OTTO", b"true"].contains(&signature),
            "{face:?} is a TrueType or OpenType file"
        );
        assert_eq!(Face::DRAWN[face.drawn_index().expect("drawn")], face);
    }
    assert_eq!(Face::DRAWN.len() + own.len(), Face::BUNDLED.len());
    assert_eq!(
        serde_json::from_value::<Face>(json!("hologram-sans")).ok(),
        Some(Face::Unbundled)
    );

    // Proportional faces set the interface, headings and numerals; only a
    // monospace face sets code.
    let mut written = original_written();
    written["typography"]["faces"]["display"] = json!("orbitron");
    written["typography"]["faces"]["monospace"] = json!("jetbrains-mono");
    let theme = Theme::parse(&written.to_string()).expect("drawable");
    assert_eq!(theme.typography.faces.display, Face::Orbitron);
    written["typography"]["faces"]["interface"] = json!("jetbrains-mono");
    assert_err_contains(
        Theme::parse(&written.to_string()),
        &[
            "its interface face is not a bundled proportional face; name one of original, \
           dejavu-sans, dejavu-serif, orbitron, space-grotesk, cabin",
        ],
    );
    let drawable = Faces {
        interface: Face::JetbrainsMono,
        heading: Face::Unbundled,
        monospace: Face::Cabin,
        ..theme.typography.faces
    }
    .drawable();
    assert_eq!(
        drawable,
        Faces {
            interface: Face::Original,
            heading: Face::Original,
            display: Face::Orbitron,
            monospace: Face::Original,
        }
    );
}

#[test]
fn a_theme_installs_for_other_programs_exactly_the_bundled_faces_their_systems_lack() {
    for face in Face::BUNDLED {
        let files = face.installed_files();
        match face {
            Face::Original => assert_eq!((face.font_name(), files), (None, None)),
            Face::DejavuSans
            | Face::DejavuSerif
            | Face::DejavuSansMono
            | Face::DejavuSansMonoBold => {
                assert!(face
                    .font_name()
                    .is_some_and(|name| name.starts_with("DejaVu ")));
                assert_eq!(files, None, "{face:?} is a required system font");
            }
            _ => {
                let [file, license] = files.unwrap_or_else(|| panic!("{face:?} is installed"));
                let drawn = face.proportional_bytes().or(face.monospace_bytes());
                assert_eq!(Some(file.bytes), drawn, "{face:?}");
                assert!(file.name.ends_with(".ttf"), "{}", file.name);
                let license = std::str::from_utf8(license.bytes).expect("a text");
                assert!(
                    license.contains("SIL OPEN FONT LICENSE Version 1.1"),
                    "{face:?}"
                );
                assert!(face.font_name().is_some(), "{face:?} is found by name");
            }
        }
    }
    assert_eq!(Face::Unbundled.installed_files(), None);

    assert_eq!(Faces::ORIGINAL.installed(), Vec::<Face>::new());
    let faces = Faces {
        interface: Face::Cabin,
        heading: Face::Orbitron,
        display: Face::Orbitron,
        monospace: Face::JetbrainsMono,
    };
    assert_eq!(
        faces.installed(),
        vec![Face::Orbitron, Face::Cabin, Face::JetbrainsMono],
        "each once, in the registry's order"
    );
    // A face named where it cannot be drawn is never installed.
    let misplaced = Faces {
        interface: Face::JetbrainsMono,
        ..Faces::ORIGINAL
    };
    assert_eq!(misplaced.installed(), Vec::<Face>::new());
}

#[test]
fn the_probe_gives_every_colour_role_a_colour_of_its_own_that_original_never_draws() {
    let original = readability::colours(&Theme::original());
    let probe = readability::colours(&probe::theme());
    assert_eq!(
        original.keys().collect::<Vec<_>>(),
        probe.keys().collect::<Vec<_>>()
    );
    let taken: std::collections::HashSet<_> = original
        .values()
        .map(|colour| colour.rgb_channels())
        .collect();
    let mut seen = std::collections::HashSet::new();
    for (path, colour) in &probe {
        let [red, green, blue] = colour.rgb_channels();
        assert!(!taken.contains(&[red, green, blue]), "{path}");
        assert!(
            probe::PROBE_RED_RANGE.contains(&red)
                && probe::PROBE_GREEN_RANGE.contains(&green)
                && probe::PROBE_BLUE_RANGE.contains(&blue),
            "{path} fell outside the probe's convex RGB box: [{red}, {green}, {blue}]"
        );
        assert!(seen.insert([red, green, blue]), "{path} shares a colour");
        assert_eq!(colour.alpha(), original[path].alpha(), "{path}");
    }
    // No Original colour lies inside the probe box or along any black-shadow
    // darkening ray into it, so antialiasing between probe roles cannot match
    // an Original colour.
    for (path, colour) in &original {
        let [red, green, blue] = colour.rgb_channels();
        if [red, green, blue] == [0, 0, 0] {
            continue;
        }
        let lo = ((f64::from(red) - 1.0) / f64::from(*probe::PROBE_RED_RANGE.end()))
            .max((f64::from(blue) - 1.0) / f64::from(*probe::PROBE_BLUE_RANGE.end()))
            .max(0.001);
        let hi = ((f64::from(red) + 1.0) / f64::from(*probe::PROBE_RED_RANGE.start()))
            .min((f64::from(blue) + 1.0) / f64::from(*probe::PROBE_BLUE_RANGE.start()))
            .min(1.0);
        let in_cone =
            lo <= hi && f64::from(green) - 1.0 <= f64::from(*probe::PROBE_GREEN_RANGE.end()) * hi;
        assert!(
            !in_cone,
            "Original role {path} ({colour:?}) falls inside the probe's blend cone"
        );
    }
    assert!(probe::theme().validate().is_ok());
    assert!(!ThemeName::new(probe::NAME).expect("a name").is_shipped());
}

#[test]
fn trusted_mask_encoding_omits_empty_masks_and_round_trips_runs() {
    assert_eq!(probe::encode_trusted_mask(3, 2, &[0; 6]), None);
    let mask = [1, 1, 0, 1, 0, 0];
    let encoded = probe::encode_trusted_mask(3, 2, &mask).expect("mask has trusted pixels");
    assert_eq!(&encoded[..8], &probe::TRUSTED_MASK_MAGIC);
    let (chunks, remainder) = encoded[8..].as_chunks::<4>();
    assert!(remainder.is_empty());
    let words: Vec<u32> = chunks
        .iter()
        .map(|chunk| u32::from_le_bytes(*chunk))
        .collect();
    assert_eq!(words, vec![3, 2, 0, 2, 1, 1, 2]);
    assert_eq!(
        probe::trusted_mask_path(std::path::Path::new("dir/a.b-text-100.png")),
        std::path::PathBuf::from("dir/a.b-text-100.trusted-mask")
    );
}

/// Attached published themes are reader-local and never cross the wire, so Snapshot equality
/// compares wire state and ignores differing attached themes.
#[test]
fn a_snapshot_that_crossed_the_wire_equals_the_one_it_was_sent_from() {
    let mut sent = neon_snapshot(published_neon());
    sent.revision = 4;
    let received: Snapshot =
        serde_json::from_str(&serde_json::to_string(&sent).expect("written")).expect("read");
    assert_eq!(received.theme, None);
    assert_eq!(received, sent);
    assert_ne!(
        received,
        Snapshot {
            revision: 5,
            ..sent.clone()
        }
    );
}

/// Guards Snapshot::scheme() and AdoptedAppearance scheme selection: Original is Dark, Paper is
/// Light, unknown unshipped themes default to Dark, and published themes supply their own scheme.
#[test]
fn the_chosen_theme_says_whether_the_appearance_is_dark_or_light() {
    assert_eq!(Snapshot::default().scheme(), Scheme::Dark);
    assert_eq!(choosing("paper").scheme(), Scheme::Light);
    assert_eq!(choosing("neon").scheme(), Scheme::Dark);
    let mut neon = published_neon();
    neon.theme.scheme = Scheme::Light;
    assert_eq!(neon_snapshot(neon).scheme(), Scheme::Light);
    let _guard = AdoptedAppearance::adopt(choosing("paper"));
    assert_eq!(super::super::scheme(), Scheme::Light);
    adopt(Snapshot::default());
    assert_eq!(super::super::scheme(), Scheme::Dark);
}

/// Guards portal accent color: Original uses its default green or lifts the chosen accent off dark
/// surfaces, whereas Paper always uses its own shell mark regardless of the chosen accent.
#[test]
fn the_portal_accent_is_the_colour_the_chosen_theme_marks_things_in() {
    let rgb = |(r, g, b): (f64, f64, f64)| {
        [r, g, b].map(|channel| (channel * 255.0).round().clamp(0.0, 255.0) as u8)
    };
    assert_eq!(
        rgb(Snapshot::default().portal_accent()),
        super::super::ORIGINAL_ACCENT_RGB
    );
    let dark_red = Accent::from_rgb([40, 0, 0]);
    let mut chosen = Snapshot::default();
    chosen.preferences.accent = dark_red;
    assert_eq!(
        Some(rgb(chosen.portal_accent())),
        dark_red.effective_rgb_in(&Theme::original())
    );
    let paper = named("paper").expect("Paper ships");
    assert!(paper.keeps_own_accent);
    let _guard = AdoptedAppearance::guard();
    for accent in [Accent::ORIGINAL, dark_red, Accent::from_rgb([255, 120, 0])] {
        let mut snapshot = choosing("paper");
        snapshot.preferences.accent = accent;
        assert_eq!(
            rgb(snapshot.portal_accent()),
            paper.palette.shell.seed.rgb_channels()
        );
        adopt(snapshot);
        assert_eq!(accent.effective_rgb(), None, "{accent:?}");
        assert_eq!(accent.effective_rgb_in(&paper), None, "{accent:?}");
    }
}

/// Unshipped published themes preserve valid scenes over Original (which names none), while
/// silently dropping unknown moments, timelines this build cannot read, and out-of-bounds
/// durations.
#[test]
fn a_published_theme_s_scenes_are_taken_moment_by_moment() {
    use super::scenes::{Moment, Scene, Scenes};
    let timeline = json!({"steps": [{"draw": [{"fill": {"color": "curtain"}}]}]});
    let unlock = json!({"duration_ms": 800, "timeline": timeline});
    let mut neon = published_neon();
    neon.theme.scenes = Scenes {
        unlock: Some(serde_json::from_value::<Scene>(unlock).expect("a scene")),
        ..Scenes::NONE
    };
    let bytes = neon.to_bytes().expect("written");
    assert_eq!(Published::read(&bytes).expect("read back"), neon);

    let read = mutate_published(&neon, |newer| {
        newer["theme"]["scenes"]["maximise"] = json!({"duration_ms": 300, "timeline": timeline});
        newer["theme"]["scenes"]["lock"] = json!({"duration_ms": 500, "timeline": "a later form"});
        newer["theme"]["scenes"]["resume"] = json!({"duration_ms": 9000, "timeline": timeline});
    })
    .expect("still drawn");
    assert_eq!(
        read.theme.scenes.at(Moment::Unlock),
        neon.theme.scenes.unlock.as_ref()
    );
    assert_eq!(
        read.theme.scenes.at(Moment::Lock),
        None,
        "a scene this build cannot read plays nothing"
    );
    assert_eq!(read.theme.scenes.at(Moment::Resume), None);

    // Original names no scenes, and its file and its publication say
    // nothing of them.
    let original = serde_json::to_string(&Theme::original()).expect("written");
    assert!(!original.contains("scenes"));
}

/// A theme writes each scene's timeline. One this build cannot read, or past its limits, refuses a
/// theme's own file and says why; a published theme goes without that scene and keeps the rest.
#[test]
fn a_scene_s_timeline_is_read_whole_or_refused_by_name() {
    use super::scenes::{Moment, Scene};
    let drawing = |draw: Value| json!({"steps": [{"draw": [draw]}]});
    let known = drawing(json!({"fill": {"color": {"fade": ["curtain", "progress"]}}}));
    let sci_fi = named("sci-fi").expect("Sci-Fi ships");
    let file = |lock: &Value| {
        let mut written = serde_json::to_value(&sci_fi).expect("json");
        written["scenes"]["lock"] = lock.clone();
        Theme::parse(&written.to_string())
    };
    let published = |lock: &Value| {
        mutate_published(&published_neon(), |theme| {
            theme["theme"]["scenes"] = json!({
                "lock": lock, "unlock": {"duration_ms": 480, "timeline": known}
            });
        })
        .expect("the theme is read whatever its scene is")
        .theme
    };

    let written = json!({"duration_ms": 480, "timeline": known});
    for theme in [file(&written).expect("a theme's file"), published(&written)] {
        let scene = theme.scenes.at(Moment::Lock).expect("a scene");
        let again = serde_json::to_value(scene).expect("written");
        assert_eq!(again, written);
        assert_eq!(
            serde_json::from_value::<Scene>(again).expect("read back"),
            *scene
        );
    }

    let filling = |color: Value| drawing(json!({"fill": {"color": color}}));
    let typing = drawing(json!({"readout": {
        "lines": [["pasword"]], "left": 0, "top": 0, "shown": 1, "color": "text"
    }}));
    for (timeline, told) in [
        (drawing(json!({"ripple": {"color": "curtain"}})), "`ripple`"),
        (filling(json!("curtian")), "`curtian`"),
        (filling(json!({"fade": ["text", {"sine": 1}]})), "`sine`"),
        (filling(json!({"fade": ["text", "progres"]})), "`progres`"),
        (
            filling(json!({"fade": ["text", true]})),
            "a number or an operation",
        ),
        (typing, "`pasword`"),
        (json!({"steps": [], "loops": 3}), "`loops`"),
        (json!("a later form"), "a later form"),
        (
            json!({"steps": vec![json!({"draw": []}); 1000]}),
            "lock scene",
        ),
        (
            filling(json!({"fade": ["text", {"value": "gone"}]})),
            "gone",
        ),
    ] {
        let written = json!({"duration_ms": 480, "timeline": timeline});
        assert_err_contains(file(&written), &[told]);
        let theme = published(&written);
        assert_eq!(theme.scenes.at(Moment::Lock), None, "{told}");
        assert!(theme.scenes.at(Moment::Unlock).is_some(), "{told}");
    }
    assert_err_contains(file(&json!({"duration_ms": 480})), &["timeline"]);
    assert_err_contains(
        file(&json!({"duration_ms": 5000, "timeline": known})),
        &["lock scene"],
    );
}

#[test]
fn a_scene_outside_its_bounds_is_refused() {
    use super::scenes::{MAX_SCENE_MS, MIN_SCENE_MS};
    let shipped = named("sci-fi").expect("Sci-Fi ships");
    assert!(!shipped.scenes.is_empty(), "Sci-Fi plays scenes");
    for duration in [MIN_SCENE_MS - 1, MAX_SCENE_MS + 1] {
        let mut written: Value = serde_json::to_value(&shipped).expect("json");
        written["scenes"]["unlock"]["duration_ms"] = json!(duration);
        assert_err_contains(Theme::parse(&written.to_string()), &["unlock scene"]);
    }
}

#[test]
fn published_themes_refuse_each_nonpositive_denominator_metric() {
    let good = published_neon();
    for path in [
        "/theme/spacing/shell/start_row_height",
        "/theme/typography/shell/detail/line_height",
        "/theme/spacing/widgets/shared_row_height",
    ] {
        for value in [0, -1] {
            let result = mutate_published(&good, |written| {
                *written.pointer_mut(path).unwrap() = value.into();
            });
            assert_err_contains(result, &[&path[7..].replace('/', ".")]);
        }
    }
    assert_eq!(Published::read(&good.to_bytes().unwrap()).unwrap(), good);
}

#[test]
fn published_themes_omit_bundle_and_ignore_unknown_bundle_fields_without_losing_daylight() {
    let night = daylight::Step::at(23, 0);
    let mut bundled = 0usize;
    let mut daylight_checked = 0usize;
    for shipped in SHIPPED {
        let parsed = Theme::parse(shipped.file).expect("shipped theme parses");
        if parsed.bundle.is_none() {
            continue;
        }
        bundled += 1;
        let prefs = choosing(shipped.name).preferences;
        let day = Published::of_at(&prefs, daylight::Step::DAY);
        let at_night = Published::of_at(&prefs, night);
        if !parsed.daylight.is_empty() {
            daylight_checked += 1;
            assert_ne!(
                at_night.theme.palette, day.theme.palette,
                "{} night daylight changes the published palette",
                shipped.name
            );
        }

        let bytes = at_night.to_bytes().expect("published bytes");
        let raw: Value = serde_json::from_slice(&bytes).expect("published JSON");
        assert!(
            raw["theme"].get("bundle").is_none(),
            "{}: Published::to_bytes must omit bundle for older-build compatibility",
            shipped.name
        );

        let round_trip = Published::read(&bytes).expect("published round-trip");
        assert_eq!(
            round_trip.theme.palette, at_night.theme.palette,
            "{}: round-trip preserves published daylight palette",
            shipped.name
        );
        assert_eq!(
            round_trip.theme.bundle, parsed.bundle,
            "{}: reader keeps its own base bundle",
            shipped.name
        );

        // Simulate a document written by another build that includes `bundle` with unknown
        // top-level and `bundle.materials[0]` fields: reader must ignore `bundle` and keep
        // the published daylight palette without falling back.
        let read_with_unknown = mutate_published(&at_night, |doc| {
            doc["theme"]["bundle"] = json!({
                "bundle_schema": 2,
                "future_bundle_flag": true,
                "assets": [],
                "materials": [{
                    "id": "future-material",
                    "role": "surface_material",
                    "wgsl_path": "materials/future.wgsl",
                    "sha256": "0".repeat(64),
                    "uniforms": [
                        0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
                        0.0, 0.0
                    ],
                    "uses_clock": true,
                    "future_material_field": "unsupported"
                }]
            });
        })
        .unwrap_or_else(|error| {
            panic!(
                "{}: Published::read must ignore unknown bundle fields: {error}",
                shipped.name
            )
        });
        assert_eq!(
            read_with_unknown.theme.palette, at_night.theme.palette,
            "{}: unknown bundle fields must not drop published daylight palette",
            shipped.name
        );
        assert_eq!(
            read_with_unknown.theme.bundle, parsed.bundle,
            "{}: reader keeps its own base bundle when ignoring published bundle",
            shipped.name
        );
    }
    assert!(bundled > 0, "at least one shipped theme carries a bundle");
    assert!(
        daylight_checked > 0,
        "at least one bundled shipped theme exercises daylight"
    );

    // An unshipped theme published with unknown bundle fields also keeps its palette and
    // falls back to Original's absent bundle.
    let neon = published_neon();
    let neon_read = mutate_published(&neon, |doc| {
        doc["theme"]["bundle"] = json!({
            "bundle_schema": 2,
            "future_bundle_flag": true,
            "assets": [],
            "materials": [{
                "id": "future-material",
                "role": "surface_material",
                "wgsl_path": "materials/future.wgsl",
                "sha256": "0".repeat(64),
                "future_material_field": true
            }]
        });
    })
    .expect("unshipped published theme ignores unknown bundle fields");
    assert_eq!(neon_read, neon);
    assert!(neon_read.theme.bundle.is_none());
}

/// A SeedDesk from before recipes does not know `skin_recipes` and passes over it as it does every
/// field of a theme it has never heard of, so it keeps the whole palette. One that has recipes
/// carries them whole, and loses only those it cannot draw.
#[test]
fn published_skin_recipes_reach_those_who_know_them_and_cost_the_others_nothing() {
    use crate::appearance::skin::{Kind, STANDARD};

    let night = daylight::Step::at(23, 0);
    let paper = choosing("paper").preferences;
    let mut turned = Published::of_at(&paper, night);
    let dusk = turned.theme.palette.clone();
    assert_ne!(dusk, Published::of(&paper).theme.palette, "it turns");
    let recipes = json!({
        "button": { "ops": [
            { "draw": "standard" },
            { "when": [{ "hovered": true }], "draw": { "edge_band": {
                "side": "bottom", "thickness": { "px": 2.0 },
                "color": { "mix": ["face", "accent", 0.7] } } } },
        ] },
        "card": { "ops": [{ "draw": { "box": { "fill": { "solid": "face" } } } }] },
    });
    turned.theme.skin_recipes = serde_json::from_value(recipes.clone()).expect("recipes");
    turned.theme.validate().expect("a drawable theme");

    let written: Value = serde_json::from_slice(&turned.to_bytes().unwrap()).unwrap();
    assert_eq!(written["theme"]["skin_recipes"], recipes);
    let read = Published::read(&turned.to_bytes().unwrap()).expect("read back");
    assert_eq!(read.theme.skin_recipes, turned.theme.skin_recipes);
    assert_eq!(read.theme.palette, dusk);
    let button = Kind::Button;
    assert!(button.recipe(&read.theme).is_some());
    assert_eq!(button.variant(&read.theme), STANDARD);

    // Under a name a build does not know, recipes are what any newer field is to this one.
    let older = mutate_published(&turned, |doc| {
        let theme = parent_object(doc, &["theme"]);
        let recipes = theme.remove("skin_recipes").expect("published recipes");
        theme.insert("skin_recipes_to_come".into(), recipes);
    })
    .expect("a field nobody here knows is passed over");
    assert_eq!(older.theme.palette, dusk);
    assert!(older.theme.skin_recipes.is_empty());

    // Operations, controls and shapes from a later SeedDesk, and values past the limits, cost the
    // theme that one recipe.
    for newer in [
        json!({ "ops": [{ "draw": { "hologram": { "depth": 3 } } }] }),
        json!({ "ops": [{ "draw": "standard", "easing": "spring" }] }),
        json!({ "ops": [] }),
        json!({ "ops": [{ "within": "thumb", "draw": "standard" }] }),
        json!("bevelled"),
        json!(null),
    ] {
        let read = mutate_published(&turned, |doc| {
            doc["theme"]["skin_recipes"]["button"] = newer.clone();
            doc["theme"]["skin_recipes"]["hologram"] = recipes["card"].clone();
        })
        .expect("still drawn");
        assert_eq!(read.theme.palette, dusk, "{newer}");
        assert!(button.recipe(&read.theme).is_none(), "{newer}");
        assert!(Kind::Card.recipe(&read.theme).is_some());
    }
    for unreadable in [json!([]), json!("recipes"), json!(null), json!({})] {
        let read = mutate_published(&turned, |doc| {
            doc["theme"]["skin_recipes"] = unreadable.clone();
        })
        .expect("still drawn");
        assert_eq!(read.theme.palette, dusk);
        assert!(read.theme.skin_recipes.is_empty());
    }

    // Themes without recipes are written as they always were.
    let neon = published_neon();
    let plain: Value = serde_json::from_slice(&neon.to_bytes().unwrap()).unwrap();
    assert!(plain["theme"].get("skin_recipes").is_none());
    assert_eq!(Published::read(&neon.to_bytes().unwrap()).unwrap(), neon);
}

#[test]
fn published_themes_strip_legacy_desktop_print_and_preserve_kohaku_bundle() {
    let kohaku = named("kohaku").expect("kohaku ships");
    let expected_bg = kohaku
        .bundle
        .as_ref()
        .and_then(|bundle| bundle.background_image.clone())
        .expect("kohaku carries bundle.background_image");
    let published = Published {
        accent: Accent::ORIGINAL,
        theme: kohaku.clone(),
    };
    for legacy in [json!("koi"), json!("another-print"), json!(null)] {
        let read = mutate_published(&published, |doc| {
            doc["theme"]["desktop_print"] = legacy.clone();
        })
        .unwrap_or_else(|error| {
            panic!("legacy desktop_print={legacy} must be ignored cleanly: {error}")
        });
        assert_eq!(
            read.theme
                .bundle
                .as_ref()
                .and_then(|bundle| bundle.background_image.as_ref()),
            Some(&expected_bg),
            "kohaku keeps its local base bundle background_image when reading legacy published doc"
        );
    }

    // Legacy `desktop_print` on an unshipped theme is also safely stripped.
    let neon = published_neon();
    let neon_read = mutate_published(&neon, |doc| {
        doc["theme"]["desktop_print"] = json!("koi");
    })
    .expect("unshipped published theme ignores legacy desktop_print");
    assert_eq!(neon_read, neon);

    // Direct Theme::parse refuses unknown legacy `desktop_print` field.
    let mut written = serde_json::to_value(&kohaku).expect("kohaku serializes");
    written["desktop_print"] = json!("koi");
    assert!(Theme::parse(&written.to_string()).is_err());
}
