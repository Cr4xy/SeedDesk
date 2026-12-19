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
        &["skins"],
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
fn a_theme_name_or_skin_variant_this_build_does_not_know_draws_original_and_the_standard_skin() {
    let _guard = AdoptedAppearance::adopt(choosing("neon"));
    assert_eq!(*current(), Theme::original());
    assert_eq!(
        current()
            .skins
            .variant("button", &[skins::STANDARD, "bevel"]),
        skins::STANDARD
    );
    let skinned = Skins::standard().with("button", "hologram");
    assert_eq!(
        skinned.variant("button", &[skins::STANDARD, "bevel"]),
        skins::STANDARD
    );
    assert_eq!(
        Skins::standard()
            .with("button", "bevel")
            .variant("button", &[skins::STANDARD, "bevel"]),
        "bevel"
    );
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

/// Rolling scanlines that change four times a second: a flash.
fn rolling_scanlines() -> Vec<crate::appearance::effect::Layer> {
    vec![crate::appearance::effect::Layer {
        name: "scanlines".into(),
        parameters: [("strength", 0.08), ("period", 3.0), ("speed", 12.0)]
            .into_iter()
            .map(|(name, value)| {
                (
                    name.to_owned(),
                    crate::appearance::effect::Value::Number(value),
                )
            })
            .collect(),
    }]
}

/// No theme may opt out of accessibility bounds: accessibility_opt_outs is rejected in theme files
/// as an unknown field, ignored in published documents, and flash/effect limits always apply.
#[test]
fn no_theme_opts_out_of_the_flash_and_effect_bounds() {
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

    // A screen effect changing faster than the bound is left out whole.
    let mut rolling = published_neon();
    rolling.theme.effect = Some(rolling_scanlines());
    assert!(rolling.theme.validate().is_err());
    let read = mutate_published(&neon, |written| {
        written["theme"]["effect"] = serde_json::to_value(rolling_scanlines()).expect("json");
        written["theme"]["accessibility_opt_outs"] = json!({ "flashing": true });
    })
    .expect("drawn");
    assert_eq!(read.theme.effect, None);
}

/// Skins is an open map, so overlaying a published theme onto Original (which names no skins) must
/// preserve all published skin entries rather than keeping only keys present in the base.
#[test]
fn a_published_theme_carries_its_skin_choices_to_a_reader_that_does_not_ship_it() {
    let mut neon = published_neon();
    neon.theme.skins = Skins::standard()
        .with("button", "hologram")
        .with("menu_panel", "bracketed");
    let bytes = neon.to_bytes().expect("written");
    let read = Published::read(&bytes).expect("read back");
    assert_eq!(read, neon, "every skin choice travels");
    assert_eq!(
        read.theme
            .skins
            .variant("button", &["standard", "hologram"]),
        "hologram",
        "a reader that knows the variant draws it"
    );
    assert_eq!(
        read.theme.skins.variant("menu_panel", &["standard"]),
        "standard",
        "a reader that does not know the variant draws standard"
    );

    // A newer SeedDesk writing one entry in a form this build cannot hold
    // keeps every other choice, and that kind draws as standard.
    let read = mutate_published(&neon, |newer| {
        newer["theme"]["skins"]["slider"] = json!({"variant": "plasma", "speed": 2});
    })
    .expect("still drawn");
    assert_eq!(read.theme.skins, neon.theme.skins);

    // An older document that wrote no skins keeps the reader's own.
    let read = mutate_published(&neon, |older| {
        parent_object(older, &["theme"]).remove("skins");
    })
    .expect("still drawn");
    assert_eq!(read.theme.skins, Skins::standard());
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
/// silently dropping unknown moments, unknown scene names, and out-of-bounds durations.
#[test]
fn a_published_theme_s_scenes_are_taken_moment_by_moment() {
    use super::scenes::{Moment, Scene, SceneName, Scenes};
    let mut neon = published_neon();
    neon.theme.scenes = Scenes {
        unlock: Some(Scene {
            name: SceneName::BootReadout,
            duration_ms: 800,
        }),
        ..Scenes::NONE
    };
    let bytes = neon.to_bytes().expect("written");
    assert_eq!(Published::read(&bytes).expect("read back"), neon);

    let read = mutate_published(&neon, |newer| {
        newer["theme"]["scenes"]["maximise"] = json!({"name": "crt_warmup", "duration_ms": 300});
        newer["theme"]["scenes"]["lock"] = json!({"name": "hologram_fold", "duration_ms": 500});
        newer["theme"]["scenes"]["resume"] = json!({"name": "lights_up", "duration_ms": 9000});
    })
    .expect("still drawn");
    assert_eq!(
        read.theme.scenes.at(Moment::Unlock),
        neon.theme.scenes.unlock
    );
    assert_eq!(
        read.theme.scenes.at(Moment::Lock).map(|scene| scene.name),
        Some(SceneName::Unknown),
        "a scene this build lacks plays nothing"
    );
    assert_eq!(read.theme.scenes.at(Moment::Resume), None);

    // Original names no scenes, and its file and its publication say
    // nothing of them.
    let original = serde_json::to_string(&Theme::original()).expect("written");
    assert!(!original.contains("scenes"));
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
    let mut unknown: Value = serde_json::to_value(&shipped).expect("json");
    unknown["scenes"]["unlock"]["name"] = json!("hologram_fold");
    assert!(
        Theme::parse(&unknown.to_string()).is_ok(),
        "an unknown scene draws nothing"
    );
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
