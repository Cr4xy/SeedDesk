//! The readability checker over every shipped theme, and the accent a person
//! chooses derived against each theme's own surfaces.

use super::super::{contrast_ratio, luminance, Role};
use super::readability::{self, Need};
use super::tests::{frame_dir, shipped_themes};
use super::*;
use std::collections::BTreeMap;

/// Original drawn light: every colour turned to its opposite, its opacity
/// kept. No such theme ships; it stands for one while the light derivation
/// is held to the same pairs.
fn light() -> Theme {
    let mut written = serde_json::to_value(Theme::original()).expect("written");
    fn invert(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(fields) => fields.values_mut().for_each(invert),
            serde_json::Value::String(text) => {
                if let Ok(colour) = Color::parse(text) {
                    let [red, green, blue] = colour.rgb_channels();
                    *text = Color::rgba(255 - red, 255 - green, 255 - blue, colour.alpha()).hex();
                }
            }
            _ => {}
        }
    }
    invert(&mut written["palette"]);
    written["name"] = serde_json::Value::from("light-original");
    written["scheme"] = serde_json::Value::from("light");
    serde_json::from_value(written).expect("Original turned light is a theme")
}

/// A walk over every colour a person can pick, every `step`th value of each
/// channel: the corners, the greys and the saturated faces, which is where a
/// derivation gives out.
fn cube(step: usize) -> impl Iterator<Item = [u8; 3]> {
    (0..=255_u8).step_by(step).flat_map(move |red| {
        (0..=255_u8).step_by(step).flat_map(move |green| {
            (0..=255_u8)
                .step_by(step)
                .map(move |blue| [red, green, blue])
        })
    })
}

/// What the checker holds `theme` to with high contrast off or on: the
/// theme as a person sees it with no colour of their own chosen, its own
/// accent roles laid over its palette.
fn held_shortfalls(theme: &Theme, high_contrast: bool) -> Vec<readability::Shortfall> {
    readability::shortfalls(&theme.clone().resolved(Accent::ORIGINAL), high_contrast)
}

#[track_caller]
fn assert_no_shortfalls(theme: &Theme, high_contrast: bool) {
    let found: Vec<String> = held_shortfalls(theme, high_contrast)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        found.is_empty(),
        "{} falls short{}:\n{}",
        theme.name,
        if high_contrast {
            " with high contrast"
        } else {
            ""
        },
        found.join("\n")
    );
}

fn accent_pair_ratio(
    pair: &readability::Pair,
    colours: &BTreeMap<String, Color>,
    follows: &BTreeMap<String, Role>,
    roles: &AccentRoles,
    theme: &Theme,
) -> f64 {
    let recolour = |path: &str, colour: Color| {
        follows
            .get(path)
            .map_or(colour, |role| roles.recolor(colour, *role))
    };
    readability::pair_ratio_with(pair, colours, recolour, theme)
        .expect("every declared path names a colour")
}

/// SeedDesk holds its shipped themes to WCAG 2 AA with high contrast off and on, own accent roles
/// included; this tests SeedDesk's themes, not a rule enforced on other themes.
#[test]
fn every_shipped_theme_keeps_its_declared_pairs_readable_with_high_contrast_off_and_on() {
    for theme in shipped_themes() {
        for high_contrast in [false, true] {
            assert_no_shortfalls(&theme, high_contrast);
        }
    }
}

/// A theme that writes its own accent roles is measured with them laid over
/// its palette, with high contrast on as well as off: a focus colour set
/// there reaches every role that follows it.
#[test]
fn a_theme_s_own_accent_roles_are_held_with_high_contrast_on_too() {
    let mut theme = Theme::original();
    assert!(held_shortfalls(&theme, true).is_empty());
    // As dark as the surfaces the focus ring stands on: high contrast pushes
    // a dark theme's edges lighter, but not out of a colour this dark.
    theme.accent.focus = Some(Color::rgb(24, 24, 24));
    assert!(
        readability::shortfalls(&theme, true).is_empty(),
        "the palette as written does not show the accent roles"
    );
    let found = held_shortfalls(&theme, true);
    assert!(
        found
            .iter()
            .any(|shortfall| shortfall.high_contrast && shortfall.pair.need == Need::Mark),
        "{found:?}"
    );
}

/// A chain's endpoints must stand at least the product of both pairs' needs apart; when no middle
/// colour satisfies both, the checker names the chain beside the shortfall.
#[test]
fn a_chain_drawn_in_order_is_named_with_what_its_ends_need() {
    let chain = readability::chains()
        .iter()
        .find(|chain| {
            chain.drawn == readability::Pair::mark("shell.seed", "shell.bar")
                && chain.carrying.ink == "shell.window_count_text"
        })
        .copied()
        .expect("the bar's window count is written on its accent mark");
    assert!((chain.needs() - 13.5).abs() < 1e-9);
    let mut theme = Theme::original();
    // Original writes the count dark on its light green, which is no chain.
    assert_eq!(readability::bound(&theme, &chain, None), None);
    theme.palette.shell.window_count_text = Color::rgb(255, 255, 255);
    theme.palette.shell.seed = Color::rgb(90, 90, 90);
    let bound = readability::bound(&theme, &chain, None).expect("light on mid on dark");
    assert!(
        bound.solvable,
        "white on Original's bar leaves room for a grey"
    );
    // Deep scanlines take more than the room the chain had.
    let deep = vec![crate::appearance::effect::Layer {
        name: "scanlines".into(),
        parameters: [("strength", 0.5), ("period", 2.0), ("speed", 0.0)]
            .into_iter()
            .map(|(name, value)| {
                (
                    name.to_owned(),
                    crate::appearance::effect::Value::Number(value),
                )
            })
            .collect(),
    }];
    theme.effect = Some(deep);
    let reading = crate::appearance::effect::Reading::of(theme.effect.as_deref().unwrap());
    let bound = readability::bound(&theme, &chain, Some(&reading)).expect("still in order");
    assert!(!bound.solvable, "{bound}");
    let named = readability::shortfalls(&theme, false)
        .into_iter()
        .find(|shortfall| shortfall.pair == chain.carrying || shortfall.pair == chain.drawn)
        .expect("a link of the chain falls short");
    let text = named.to_string();
    assert!(
        text.contains("shell.seed is chained") && text.contains("13.5:1") && text.contains("split"),
        "{text}"
    );
}

/// The guide's example brief ("The recipe", docs/agents/reference/THEMING.md): Sci-Fi with still
/// scanlines and soft vignette, roles tuned via example_brief.json, and a plain desktop without
/// living background.
fn example_brief() -> Theme {
    fn overlay(target: &mut serde_json::Value, written: &serde_json::Value) {
        match (target, written) {
            (serde_json::Value::Object(target), serde_json::Value::Object(written)) => {
                for (key, value) in written {
                    let slot = target
                        .get_mut(key)
                        .unwrap_or_else(|| panic!("the brief moves {key}, which no theme has"));
                    overlay(slot, value);
                }
            }
            (target, written) => *target = written.clone(),
        }
    }
    let mut written =
        serde_json::to_value(named("sci-fi").expect("Sci-Fi ships")).expect("a theme is JSON");
    let brief: serde_json::Value =
        serde_json::from_str(include_str!("example_brief.json")).expect("the brief is JSON");
    overlay(&mut written, &brief);
    Theme::parse(&written.to_string()).expect("the brief is a theme")
}

/// Verifies the guide's example brief (text planned ~7:1 under scanlines and soft vignette) is
/// buildable on standard roles without breaking chains, high contrast, status colours, or distinct
/// sets.
#[test]
fn the_guide_s_example_brief_with_scanlines_and_a_soft_vignette_is_buildable() {
    let brief = example_brief();
    let layers: Vec<&str> = brief
        .effect
        .iter()
        .flatten()
        .map(|layer| layer.name.as_str())
        .collect();
    assert_eq!(layers, ["scanlines", "vignette"]);
    let reading = crate::appearance::effect::Reading::of(brief.effect.as_deref().unwrap());
    let unsolvable: Vec<String> = readability::chains()
        .iter()
        .filter_map(|chain| readability::bound(&brief, chain, Some(&reading)))
        .filter(|bound| !bound.solvable)
        .map(|bound| bound.to_string())
        .collect();
    assert!(unsolvable.is_empty(), "{}", unsolvable.join("\n"));
    for high_contrast in [false, true] {
        assert_no_shortfalls(&brief, high_contrast);
    }
    assert_eq!(readability::indistinct_statuses(&brief), []);
    assert_eq!(readability::indistinct_sets(&brief), []);
}

#[test]
fn the_report_holds_every_pair_as_the_checker_measures_it() {
    for theme in shipped_themes() {
        let report = super::report::report(&theme);
        let pairs = report["pairs"].as_array().expect("pairs");
        assert_eq!(pairs.len(), readability::pairs().count(), "{}", theme.name);
        assert!(
            pairs.iter().all(|pair| pair["reads"] == true),
            "{}: the report agrees with the checker",
            theme.name
        );
        let text = pairs
            .iter()
            .find(|pair| pair["ink"] == "shell.text" && pair["ground"] == "shell.bar")
            .expect("the bar's text");
        let written = text["written"].as_f64().expect("measured");
        assert!(written >= readability::TEXT, "{}: {written}", theme.name);
        assert_eq!(text["effect"].is_null(), theme.effect.is_none());
    }
}

/// Every role whose name says it is text is declared on at least one ground
/// it is drawn on, so no text escapes the checker by being left out.
#[test]
fn every_text_role_is_declared_on_a_ground_it_is_drawn_on() {
    let inks: std::collections::BTreeSet<&str> =
        readability::pairs().map(|pair| pair.ink).collect();
    let missing: Vec<String> = readability::colours(&Theme::original())
        .into_keys()
        .filter(|path| {
            let role = path.rsplit('.').next().unwrap_or(path);
            role.split('_').any(|word| word == "text")
        })
        .filter(|path| !inks.contains(path.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "these text roles are drawn on no declared ground:\n{}",
        missing.join("\n")
    );
}

#[test]
fn every_shipped_theme_keeps_its_status_colours_apart_from_each_other_and_the_accent() {
    for theme in shipped_themes() {
        let close = readability::indistinct_statuses(&theme);
        assert!(
            close.is_empty(),
            "{}: {}",
            theme.name,
            close
                .iter()
                .map(|(one, other, apart)| format!("{one} and {other} are {apart:.1} apart"))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}

/// Colours that tell things apart by colour alone — chat groups, models,
/// kinds of job — stay as far apart as status colours in every shipped
/// theme, and every path a set names is a colour role.
#[test]
fn every_shipped_theme_keeps_the_colours_that_tell_things_apart_apart() {
    let original = readability::colours(&Theme::original());
    for set in readability::distinct_sets() {
        assert!(set.roles.len() >= 2, "{}", set.meaning);
        for path in set.roles {
            assert!(original.contains_key(*path), "{path} names no colour role");
        }
    }
    for theme in shipped_themes() {
        let close = readability::indistinct_sets(&theme.clone().resolved(Accent::ORIGINAL));
        assert!(
            close.is_empty(),
            "{}: {}",
            theme.name,
            close
                .iter()
                .map(|(meaning, one, other, apart)| format!(
                    "{meaning}: {one} and {other} are {apart:.1} apart"
                ))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    let mut merged = Theme::original();
    merged.palette.mutator.models.cursor = merged.palette.mutator.models.claude;
    assert!(readability::indistinct_sets(&merged)
        .iter()
        .any(|(meaning, ..)| *meaning == "the agent models"));
}

#[test]
fn every_face_a_shipped_theme_names_is_bundled() {
    for theme in shipped_themes() {
        assert_eq!(theme.typography.faces.refusal(), None, "{}", theme.name);
        for role in FaceRole::ALL {
            let face = theme.typography.faces.named(role);
            assert!(Face::BUNDLED.contains(&face), "{}: {face:?}", theme.name);
        }
    }
    for face in Face::BUNDLED {
        assert!(
            matches!(
                face,
                Face::Original | Face::DejavuSans | Face::DejavuSansMono
            ) || face.drawn_index().is_some(),
            "{face:?} is drawn nowhere"
        );
    }
}

/// Which roles each pair names follow which accent role, and the pairs that
/// a chosen accent can move at all and the theme itself keeps readable: a
/// pair the theme already leaves short is listed for it, whatever the accent.
fn moved_by_an_accent(theme: &Theme) -> (BTreeMap<String, Role>, Vec<readability::Pair>) {
    let follows = readability::follows(theme);
    let own: Vec<readability::Pair> = readability::shortfalls(theme, false)
        .into_iter()
        .map(|shortfall| shortfall.pair)
        .collect();
    let pairs = readability::pairs()
        .filter(|pair| matches!(pair.need, Need::Text | Need::Display | Need::Mark))
        .filter(|pair| follows.contains_key(pair.ink) || follows.contains_key(pair.ground))
        .filter(|pair| !own.contains(pair))
        .copied()
        .collect();
    (follows, pairs)
}

/// Derived accents keep recoloured text and marks readable; selection fill is left to the theme
/// because on dark themes a tint dark enough for muted text cannot also stand 1.5:1 from a dark
/// surface. Themes keeping their own accent ignore chosen colours and rely on their own pairs.
#[test]
fn any_chosen_color_keeps_every_shipped_theme_readable() {
    let mut themes = shipped_themes();
    themes.push(light());
    for theme in themes {
        if theme.keeps_own_accent {
            for rgb in cube(51) {
                assert_eq!(
                    theme.clone().resolved(Accent::from_rgb(rgb)),
                    theme.clone().resolved(Accent::ORIGINAL),
                    "{}: {rgb:?} reached a theme that keeps its own accent",
                    theme.name
                );
            }
            continue;
        }
        let ground = AccentGround::of(&theme);
        let colours = readability::colours(&theme);
        let (follows, pairs) = moved_by_an_accent(&theme);
        let step = if theme.name == ORIGINAL_NAME { 9 } else { 17 };
        let mut checked = 0;
        let mut worst: BTreeMap<(&str, &str), ([u8; 3], f64)> = BTreeMap::new();
        for rgb in cube(step) {
            let roles = AccentRoles::chosen_on(rgb, &ground);
            for pair in &pairs {
                let ratio = accent_pair_ratio(pair, &colours, &follows, &roles, &theme);
                let needed = pair.need.ratio().expect("a held pair");
                if ratio + 1e-9 < needed {
                    let entry = worst.entry((pair.ink, pair.ground)).or_insert((rgb, ratio));
                    if ratio < entry.1 {
                        *entry = (rgb, ratio);
                    }
                }
            }
            checked += 1;
        }
        assert!(
            worst.is_empty(),
            "{}: a chosen colour leaves these short:\n{}",
            theme.name,
            worst
                .iter()
                .map(|((ink, ground), (rgb, ratio))| format!(
                    "{ink} on {ground}: {ratio:.2}:1 at {rgb:?}"
                ))
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(
            checked > 4_000,
            "{}: the colour cube is sampled",
            theme.name
        );
        assert!(
            pairs.iter().any(|pair| pair.need == Need::Mark),
            "{}: some mark follows the accent",
            theme.name
        );
    }
}

/// A light theme takes the chosen colour down until its marks stand out of
/// light surfaces and white text reads on it, and lifts its tints until dark
/// text reads on them; a colour already dark enough is drawn as picked.
#[test]
fn a_light_theme_darkens_the_chosen_accent_and_lightens_its_tints() {
    let ground = AccentGround::of(&light());
    assert_eq!(ground.scheme, Scheme::Light);
    for rgb in [
        [116, 172, 248],
        [255, 255, 0],
        [255, 255, 255],
        [90, 200, 183],
    ] {
        let roles = AccentRoles::chosen_on(rgb, &ground);
        let accent = roles.accent.expect("set").rgb_channels();
        assert!(luminance(accent) <= 0.1 + 1e-9, "{rgb:?} -> {accent:?}");
        assert!(contrast_ratio([255; 3], accent) >= 7.0, "{rgb:?}");
        let selection = roles.selection.expect("set").rgb_channels();
        assert!(luminance(selection) > luminance(accent), "{rgb:?}");
        assert_eq!(roles.on_accent, Some(Color::rgb(255, 255, 255)));
    }
    let dark_enough = [20, 40, 120];
    assert_eq!(
        AccentRoles::chosen_on(dark_enough, &ground)
            .accent
            .map(Color::rgb_channels),
        Some(dark_enough),
        "a colour already dark enough is drawn as picked"
    );
}

/// The derivation as it was before themes, for Original's dark surfaces:
/// lifted to a luminance of 0.36, tints deepened to 0.026 and 0.076.
fn before_themes(rgb: [u8; 3]) -> [u32; 4] {
    fn blended(from: [u8; 3], toward: [u8; 3], reached: impl Fn([u8; 3]) -> bool) -> [u8; 3] {
        let mix = |fraction: f64| {
            let mut mixed = [0_u8; 3];
            for (index, channel) in mixed.iter_mut().enumerate() {
                let start = f64::from(from[index]);
                let end = f64::from(toward[index]);
                *channel = (start + (end - start) * fraction).round().clamp(0.0, 255.0) as u8;
            }
            mixed
        };
        let (mut low, mut high) = (0.0_f64, 1.0_f64);
        for _ in 0..16 {
            let middle = f64::midpoint(low, high);
            if reached(mix(middle)) {
                high = middle;
            } else {
                low = middle;
            }
        }
        mix(high)
    }
    let readable = if luminance(rgb) >= 0.36 {
        rgb
    } else {
        let brightest = rgb.iter().copied().max().unwrap_or(0);
        let raised = if brightest == 0 {
            rgb
        } else {
            let scale = 255.0 / f64::from(brightest);
            rgb.map(|channel| (f64::from(channel) * scale).round().min(255.0) as u8)
        };
        if luminance(raised) >= 0.36 {
            blended(rgb, raised, |candidate| luminance(candidate) >= 0.36)
        } else {
            blended(raised, [255; 3], |candidate| luminance(candidate) >= 0.36)
        }
    };
    let tinted = |percent: u32, ceiling: f64| {
        let tint = readable.map(|channel| ((u32::from(channel) * percent) / 100) as u8);
        if luminance(tint) <= ceiling {
            tint
        } else {
            blended(tint, [0; 3], |candidate| luminance(candidate) <= ceiling)
        }
    };
    let opaque = |[red, green, blue]: [u8; 3]| u32::from_be_bytes([255, red, green, blue]);
    [
        opaque(readable),
        opaque(tinted(24, 0.026)),
        opaque(tinted(36, 0.076)),
        opaque(tinted(25, 0.076)),
    ]
}

/// Original with a chosen accent is drawn as it was before themes, except
/// where the shades derived then left a declared pair unreadable: the
/// derivation moves a shade only as far as the theme's own pairs need.
#[test]
fn a_chosen_accent_draws_original_as_before_themes_unless_a_declared_pair_needed_more() {
    let original = Theme::original();
    let ground = readability::original_ground();
    let colours = readability::colours(&original);
    let (follows, pairs) = moved_by_an_accent(&original);
    let readable_with = |roles: &AccentRoles| {
        pairs.iter().all(|pair| {
            accent_pair_ratio(pair, &colours, &follows, roles, &original) + 1e-9
                >= pair.need.ratio().expect("a held pair")
        })
    };
    for rgb in cube(9) {
        let roles = AccentRoles::chosen_on(rgb, ground);
        let [accent, selection, active_control, pressed_control] =
            before_themes(rgb).map(Color::from_argb);
        let before = AccentRoles {
            accent: Some(accent),
            focus: Some(accent),
            selection: Some(selection),
            active_control: Some(active_control),
            pressed_control: Some(pressed_control),
            on_accent: roles.on_accent,
        };
        assert!(
            roles == before || !readable_with(&before),
            "{rgb:?} derives other shades although the old ones kept every declared pair readable"
        );
    }
}

/// Writes every shipped theme's shortfalls, with high contrast off and on,
/// into `shortfalls.txt` in the directory `SEEDDESK_APP_FRAME_DIR` names: the
/// list a theme author works down while making a theme readable.
#[test]
#[ignore = "manual diagnostic run by hand to list the shipped themes' readability shortfalls"]
fn write_shortfalls() {
    let directory = frame_dir();
    let mut text = String::new();
    for theme in shipped_themes() {
        for high_contrast in [false, true] {
            for shortfall in held_shortfalls(&theme, high_contrast) {
                text.push_str(&format!("{}: {shortfall}\n", theme.name));
            }
        }
        for (one, other, apart) in readability::indistinct_statuses(&theme) {
            text.push_str(&format!(
                "{}: status {one} and {other} are {apart:.1} apart\n",
                theme.name
            ));
        }
        for (meaning, one, other, apart) in readability::indistinct_sets(&theme) {
            text.push_str(&format!(
                "{}: {meaning}: {one} and {other} are {apart:.1} apart\n",
                theme.name
            ));
        }
    }
    seeddesk_atomic_file::write(directory.join("shortfalls.txt"), text).expect("written");
}

/// Writes super::report::report to SEEDDESK_APP_FRAME_DIR as <name>.pairs.json for themes/ and
/// <name>.draft.pairs.json for .artifacts/theme-drafts/ (recording parse errors too).
#[test]
#[ignore = "manual diagnostic run by hand to write every theme file's readability report"]
fn write_pairs() {
    let directory = frame_dir();
    let mut files = Vec::new();
    for (folder, kind) in [
        (concat!(env!("CARGO_MANIFEST_DIR"), "/themes"), ""),
        (
            concat!(env!("CARGO_MANIFEST_DIR"), "/../../.artifacts/theme-drafts"),
            ".draft",
        ),
    ] {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                files.push((path, kind));
            }
        }
    }
    files.sort();
    assert!(!files.is_empty(), "no theme file was found");
    for (path, kind) in files {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("a theme file has a name")
            .to_owned();
        let written = std::fs::read_to_string(&path).map_err(|error| error.to_string());
        let report = match written.and_then(|text| Theme::parse(&text)) {
            Ok(theme) => super::report::report(&theme),
            Err(error) => serde_json::json!({
                "schema": super::report::REPORT_SCHEMA,
                "file": path.display().to_string(),
                "error": error,
            }),
        };
        let mut text = serde_json::to_string_pretty(&report).expect("a report is JSON");
        text.push('\n');
        seeddesk_atomic_file::write(directory.join(format!("{stem}{kind}.pairs.json")), text)
            .expect("written");
    }
}

/// A closed launcher and a minimised window still answer a press. Their
/// labels must read through Sci-Fi's scanlines as text, not disabled ink.
#[test]
fn sci_fi_keeps_actionable_bar_labels_readable_through_its_effect() {
    let theme = named("sci-fi").expect("a shipped theme");
    let colours = readability::colours(&theme);
    let effect = crate::appearance::effect::Reading::of(theme.effect.as_deref().unwrap());
    for (ink, grounds) in [
        (
            "shell.pinned_closed_text",
            ["shell.pinned_closed", "shell.pinned_closed_hover"],
        ),
        (
            "shell.panel_disabled",
            ["shell.panel_inset", "shell.panel_control_hover"],
        ),
    ] {
        for ground in grounds {
            let pair = readability::Pair::text(ink, ground);
            for contrast in [false, true] {
                let ratio = readability::ratio_of(
                    &pair,
                    &colours,
                    &theme,
                    contrast,
                    (!contrast).then_some(&effect),
                )
                .unwrap();
                assert!(
                    ratio >= readability::TEXT,
                    "{ink} on {ground}: {ratio:.2}:1 (high contrast {contrast})"
                );
            }
        }
    }
}

/// Holds shipped themes to SeedDesk's full readability floor (WCAG 2 AA, high contrast,
/// status/distinct sets), unlike external themes which only require high_contrast_problems; sharded
/// 4-way for libtest parallelism.
fn assert_shipped_themes_hold_floor_shard(shard: usize) {
    // Every theme in this shard is measured before any is refused, so one run
    // names every theme's problems.
    let refused: Vec<String> = shipped_themes()
        .into_iter()
        .enumerate()
        .filter(|(index, _)| index % 4 == shard)
        .filter_map(|(_, theme)| {
            let resolved = theme.clone().resolved(Accent::ORIGINAL);
            let mut problems = readability::high_contrast_problems(&resolved);
            let steps = resolved.daylight_steps().expect("a shipped theme turns");
            for (step, shown) in &steps {
                let at = |problem: String| format!("At {}: {problem}", step.label());
                problems.extend(
                    readability::shortfalls(shown, false)
                        .iter()
                        .map(|shortfall| at(shortfall.to_string())),
                );
                problems.extend(
                    readability::indistinct_statuses(shown)
                        .into_iter()
                        .map(|(one, other, _)| at(format!("{one} and {other} stand too close"))),
                );
                problems.extend(readability::indistinct_sets(shown).into_iter().map(
                    |(meaning, one, other, _)| {
                        at(format!("{one} and {other} stand too close for {meaning}"))
                    },
                ));
            }
            (!problems.is_empty()).then(|| format!("{}:\n{}", theme.name, problems.join("\n")))
        })
        .collect();
    assert!(refused.is_empty(), "{}", refused.join("\n\n"));
}

#[test]
fn every_shipped_theme_holds_seeddesk_s_floor_at_every_step_of_the_day_shard_0() {
    assert_shipped_themes_hold_floor_shard(0);
}

#[test]
fn every_shipped_theme_holds_seeddesk_s_floor_at_every_step_of_the_day_shard_1() {
    assert_shipped_themes_hold_floor_shard(1);
}

#[test]
fn every_shipped_theme_holds_seeddesk_s_floor_at_every_step_of_the_day_shard_2() {
    assert_shipped_themes_hold_floor_shard(2);
}

#[test]
fn every_shipped_theme_holds_seeddesk_s_floor_at_every_step_of_the_day_shard_3() {
    assert_shipped_themes_hold_floor_shard(3);
}
