//! What keeps the engine blind to which themes exist: Original stands alone, a theme's name
//! decides nothing about how it is read, and shipping one takes only its file.

use super::bundle_assets::{sha256_hex, BundleBudgetTracker, SvgPathCommands};
use super::shipped::Carried;
use super::tests::{choosing, AdoptedAppearance};
use super::*;
use crate::appearance::skin::{self, tests::every_kind};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The theme's own accent, and one a person picked.
const ACCENTS: [Accent; 2] = [Accent::ORIGINAL, Accent::from_rgb([200, 40, 120])];

/// `file` under another name, written as its author would have.
fn renamed(file: &str, name: &str) -> String {
    let mut written: Value = serde_json::from_str(file).expect("a theme file is JSON");
    written["name"] = name.into();
    written.to_string()
}

/// Everything the readability checker says of `theme`, with high contrast off and on.
fn readability_problems(theme: &Theme) -> Vec<String> {
    let mut problems = readability::unmeasurable(theme);
    for high_contrast in [false, true] {
        problems.extend(
            readability::shortfalls(theme, high_contrast)
                .iter()
                .map(|shortfall| format!("high contrast {high_contrast}: {shortfall}")),
        );
    }
    problems.extend(readability::high_contrast_problems(theme));
    problems.extend(
        readability::indistinct_statuses(theme)
            .iter()
            .map(|close| format!("{close:?}")),
    );
    problems.extend(
        readability::indistinct_sets(theme)
            .iter()
            .map(|close| format!("{close:?}")),
    );
    problems
}

#[test]
fn original_stands_alone_in_a_catalogue() {
    let carried = Carried::of(vec![SHIPPED[0]], None);
    assert_eq!(carried.themes().len(), 1);
    let original = carried.named(ORIGINAL_NAME).expect("Original parses");
    assert_eq!(original.validate(), Ok(()));
    let [own, picked] = ACCENTS.map(|accent| original.clone().resolved(accent));
    assert_eq!(own.validate(), Ok(()));
    assert_eq!(picked.validate(), Ok(()));
    assert_ne!(own.accent, picked.accent, "a picked accent is taken");
    assert_eq!(readability_problems(&own), [""; 0]);
}

/// Everything a build shipping nothing but Original would ask of its one theme.
#[test]
fn original_alone_runs_the_whole_pipeline() {
    let carried = Carried::of(vec![SHIPPED[0]], None);
    for other in &SHIPPED[1..] {
        assert!(carried.named(other.name).is_none(), "{}", other.name);
    }
    let original = carried.named(ORIGINAL_NAME).expect("Original parses");
    let _adopted = AdoptedAppearance::adopt(choosing(ORIGINAL_NAME));

    assert!(original.required_built_in_permissions().is_empty());
    assert!(original.bundle.is_none());
    assert!(shipped_bundle_files(ORIGINAL_NAME).is_empty());

    for accent in ACCENTS {
        let published = Published {
            accent,
            theme: original.clone().resolved(accent),
        };
        let bytes = published.to_bytes().expect("publishable");
        assert_eq!(Published::read(&bytes).as_ref(), Ok(&published));

        for kind in skin::Kind::ALL {
            assert_eq!(kind.variant(&published.theme), skin::STANDARD);
            assert!(kind.recipe(&published.theme).is_none(), "{}", kind.name());
        }
        for (index, drawn) in every_kind(&published.theme).iter().enumerate() {
            assert!(!drawn.is_empty(), "control {index} paints nothing");
        }
    }

    for moment in scenes::Moment::ALL {
        assert!(original.scenes.at(moment).is_none(), "{}", moment.name());
    }
    assert_eq!(original.scenes.validate(), Ok(()));
    assert_eq!(original.icons.validate(), Ok(()));
    assert!(original.icons.pointer.pack.is_none());
    for event in reactions::MutatorEvent::ALL {
        assert!(original.reactions.mutator.get(event).is_none());
    }
    for event in reactions::DesktopEvent::ALL {
        assert!(original.reactions.desktop.get(event).is_none());
    }
    assert!(original.reactions.is_empty());
    for event in particles::Event::ALL {
        assert!(original.particles.at(event).is_empty(), "{}", event.name());
    }
    assert!(original.particles.is_empty());
    assert!(original.layout.is_original());
    for section in layout::BarSection::ALL {
        assert_eq!(
            layout::BarSection::ALL[original.layout.bar.position(section)],
            section
        );
    }
}

#[test]
fn a_theme_s_name_decides_nothing_about_how_it_is_read() {
    for (index, shipped) in SHIPPED.iter().enumerate().skip(1) {
        let name = format!("arch-probe-{index}");
        let known = Theme::parse(shipped.file).unwrap_or_else(|error| panic!("{error}"));
        let mut probe = Theme::parse(&renamed(shipped.file, &name))
            .unwrap_or_else(|error| panic!("{} under another name: {error}", shipped.name));
        assert_eq!(probe.name, name);
        assert_eq!(probe.validate(), known.validate(), "{}", shipped.name);
        for accent in ACCENTS {
            let known = known.clone().resolved(accent);
            let mut probe = probe.clone().resolved(accent);
            if accent == Accent::ORIGINAL {
                assert_eq!(
                    readability_problems(&probe),
                    readability_problems(&known),
                    "{}",
                    shipped.name
                );
            }
            probe.name.clone_from(&known.name);
            assert_eq!(probe, known, "{} with {accent:?}", shipped.name);
        }
        probe.name.clone_from(&known.name);
        assert_eq!(probe, known, "{}", shipped.name);
    }
}

/// A simulation's state format, its buffer scale and a material reading it are read alike whatever
/// the theme is called and wherever it comes from: SeedDesk's own themes or an asset repository.
#[test]
fn simulation_fields_are_read_alike_under_any_name_and_origin() {
    let shipped = SHIPPED
        .iter()
        .find(|shipped| {
            Theme::parse(shipped.file).is_ok_and(|theme| {
                theme.bundle.is_some_and(|bundle| {
                    let roles = |role| bundle.materials.iter().any(|m| m.role == role);
                    roles(BundleMaterialRole::PingPongSim)
                        && roles(BundleMaterialRole::LivingBackground)
                })
            })
        })
        .expect("a shipped theme declares a simulation and a living background");
    let mut written: Value = serde_json::from_str(shipped.file).expect("a theme file is JSON");
    let materials = written["bundle"]["materials"]
        .as_array_mut()
        .expect("the bundle lists materials");
    let sim = materials
        .iter()
        .position(|m| m["role"] == "ping_pong_sim")
        .expect("a simulation");
    let buffers = materials[sim]["ping_pong_id"].clone();
    materials[sim]["ping_pong_format"] = "rgba16f".into();
    materials[sim]["ping_pong_scale"] = 0.25.into();
    let reader = materials
        .iter()
        .position(|m| m["role"] == "living_background")
        .expect("a living background");
    materials[reader]["read_ping_pong_id"] = buffers.clone();

    let mut read = Vec::new();
    for index in 0..3 {
        let name = format!("sim-probe-{index}-{:x}", index * 0x9e37 + 0x51);
        let theme = Theme::parse(&renamed(&written.to_string(), &name))
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(theme.validate(), Ok(()), "{name}");
        read.push(theme);
        let mut package = written.clone();
        package["name"] = name.as_str().into();
        let package = with_an_external_module(package).to_string();
        read.push(
            repository::validate_theme(&name, &package)
                .unwrap_or_else(|error| panic!("{name} from a repository: {error}")),
        );
    }
    for theme in &read {
        let bundle = theme.bundle.as_ref().expect("bundled");
        let sim = &bundle.materials[sim];
        assert_eq!(sim.ping_pong_format, Some(BundlePingPongFormat::Rgba16f));
        assert_eq!(sim.ping_pong_scale, Some(0.25));
        assert_eq!(
            bundle.materials[reader].read_ping_pong_id,
            buffers.as_u64(),
            "{}",
            theme.name
        );
        assert_eq!(
            theme.required_built_in_permissions(),
            read[0].required_built_in_permissions()
        );
    }

    // Reading a simulation nobody declares is refused alike under every name and origin.
    materials_of(&mut written)[reader]["read_ping_pong_id"] = 9_999.into();
    for name in ["sim-probe-unknown", "sim-probe-unknown-2"] {
        let refusal = Theme::parse(&renamed(&written.to_string(), name))
            .and_then(|theme| theme.validate())
            .expect_err("an unknown simulation is refused");
        assert!(refusal.contains("no ping_pong_sim material"), "{refusal}");
        let package = with_an_external_module({
            let mut package = written.clone();
            package["name"] = name.into();
            package
        });
        assert!(repository::validate_theme(name, &package.to_string()).is_err());
    }
}

fn materials_of(theme: &mut Value) -> &mut Vec<Value> {
    theme["bundle"]["materials"]
        .as_array_mut()
        .expect("the bundle lists materials")
}

#[test]
fn a_theme_nothing_registers_loads_and_resolves() {
    let name = "arch-probe-unregistered";
    let built_in = Carried::built_in();
    assert!(built_in.named(name).is_none());
    let file = renamed(SHIPPED[0].file, name).leak();
    let carried = built_in.with_draft(file).expect("the theme is taken");
    let theme = carried.named(name).expect("the theme is carried");
    assert_eq!(theme.name, name);
    for accent in ACCENTS {
        let mut resolved = theme.clone().resolved(accent);
        assert_eq!(resolved.validate(), Ok(()));
        resolved.name = ORIGINAL_NAME.into();
        assert_eq!(resolved, Theme::original().resolved(accent));
    }
}

#[test]
fn every_theme_file_ships_original_first_and_the_others_by_name() {
    let themes = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("themes");
    let mut files = BTreeSet::new();
    for entry in std::fs::read_dir(themes).expect("the themes are beside the crate") {
        let path = entry.expect("an entry of themes/").path();
        let file = path.file_name().and_then(|name| name.to_str());
        let file = file.expect("a UTF-8 name");
        if file.starts_with('.') {
            continue;
        }
        if path.join("theme.json").is_file() {
            files.insert(file.to_owned());
        } else if let Some(name) = file.strip_suffix(".json").filter(|_| path.is_file()) {
            if !["tjm", "order"].contains(&name) {
                files.insert(name.to_owned());
            }
        }
    }
    let shipped: BTreeSet<String> = SHIPPED.iter().map(|theme| theme.name.to_owned()).collect();
    assert_eq!(shipped, files);
    assert_eq!(SHIPPED[0].name, ORIGINAL_NAME);
    assert!(
        SHIPPED[1..].is_sorted_by(|one, next| one.name < next.name),
        "the themes after Original stand in order of name, each once"
    );
    assert!(SHIPPED[1..].iter().all(|theme| theme.name != ORIGINAL_NAME));
}

#[test]
fn every_shipped_bundled_theme_ships_its_declared_sidecar_files() {
    let shipped_names: BTreeSet<&str> = SHIPPED.iter().map(|theme| theme.name).collect();
    for (theme_name, _) in super::shipped::SHIPPED_BUNDLE_FILES {
        assert!(
            shipped_names.contains(theme_name),
            "shipped bundle files entry {theme_name:?} must belong to a shipped theme"
        );
    }

    let mut bundled = 0usize;
    for shipped in SHIPPED {
        let theme = Theme::parse(shipped.file).expect("shipped theme parses");
        let files = shipped_bundle_files(shipped.name);
        match theme.bundle {
            None => assert!(
                files.is_empty(),
                "{}: theme without bundle carries no sidecar files",
                shipped.name
            ),
            Some(bundle) => {
                bundled += 1;
                // A module compiled from the theme's own source is no file beside it, so a bundle
                // may hold that alone; one without either holds nothing.
                let compiles_module = bundle
                    .wasm
                    .as_ref()
                    .is_some_and(|wasm| wasm.origin == WasmOriginPolicy::BuiltIn);
                let declares_files = !bundle.materials.is_empty()
                    || !bundle.assets.is_empty()
                    || bundle.background_image.is_some()
                    || !bundle.fonts.is_empty()
                    || (bundle.wasm.is_some() && !compiles_module);
                assert!(
                    !files.is_empty() || (compiles_module && !declares_files),
                    "{}: bundled theme auto-discovers sidecar files",
                    shipped.name
                );
                let mut declared: BTreeSet<&str> = BTreeSet::new();
                for material in &bundle.materials {
                    declared.insert(material.wgsl_path.as_str());
                    let (_, bytes) = files
                        .iter()
                        .find(|(path, _)| *path == material.wgsl_path)
                        .unwrap_or_else(|| {
                            panic!(
                                "{}: missing declared material file {:?}",
                                shipped.name, material.wgsl_path
                            )
                        });
                    assert!(
                        std::str::from_utf8(bytes).is_ok(),
                        "{}/{}: material WGSL is UTF-8",
                        shipped.name,
                        material.wgsl_path
                    );
                    assert!(
                        !bytes.is_empty() && bytes.len() as u64 <= bundle::MAX_MATERIAL_WGSL_BYTES,
                        "{}/{}: material size within bounds",
                        shipped.name,
                        material.wgsl_path
                    );
                }
                for asset in &bundle.assets {
                    declared.insert(asset.path.as_str());
                    let (_, bytes) = files
                        .iter()
                        .find(|(path, _)| *path == asset.path)
                        .unwrap_or_else(|| {
                            panic!(
                                "{}: missing declared asset file {:?}",
                                shipped.name, asset.path
                            )
                        });
                    assert!(
                        !bytes.is_empty() && bytes.len() as u64 <= asset.max_bytes,
                        "{}/{}: asset size within max_bytes",
                        shipped.name,
                        asset.path
                    );
                }
                if let Some(wasm) = &bundle.wasm {
                    declared.insert(wasm.path.as_str());
                }
                for (path, _) in files {
                    assert!(
                        declared.contains(*path),
                        "{}: sidecar file {:?} is not declared by theme.bundle",
                        shipped.name,
                        path
                    );
                }
            }
        }
    }
    assert!(bundled > 0, "at least one shipped theme carries a bundle");
}

#[test]
fn required_built_in_permissions_are_derived_purely_from_manifest_contents() {
    let hash = "0".repeat(64);
    for (index, shipped) in SHIPPED.iter().enumerate() {
        let theme = Theme::parse(shipped.file).expect("shipped theme parses");
        let mut renamed = theme.clone();
        renamed.name = format!("renamed-perm-probe-{index}");
        assert_eq!(
            renamed.required_built_in_permissions(),
            theme.required_built_in_permissions(),
            "{}: permissions must not depend on theme name",
            shipped.name
        );
    }

    let original = Theme::original();
    assert!(original.required_built_in_permissions().is_empty());

    // A background-only WASM module needs run_module without draw_overlay or read_pointer.
    let mut bg_wasm = Theme::original();
    bg_wasm.name = "custom-bg-wasm".into();
    bg_wasm.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: Vec::new(),
        materials: Vec::new(),
        wasm: Some(BundleWasmModule {
            path: "wasm/bg.wasm".into(),
            sha256: hash.clone(),
            max_fuel_per_frame: 500_000,
            max_memory_bytes: bundle::WASM_PAGE_BYTES,
            origin: WasmOriginPolicy::BuiltIn,
            uses_pointer: false,
            deforms_windows: false,
            chrome_slots: Vec::new(),
            links_controls: false,
            allowed_layers: vec![WasmDecorationLayer::Background],
        }),
        accent: None,
        background_image: None,
        fonts: BundleFonts::default(),
    });
    assert_eq!(
        bg_wasm.required_built_in_permissions(),
        RequiredBuiltInPermissions {
            desktop: RequiredDesktopOperations::default(),
            bundle: RequiredBundlePermissions {
                read_pointer: false,
                read_screen: false,
                run_module: true,
                draw_overlay: false,
                deform_windows: false,
                link_controls: false,
                react_to_windows: false,
            },
        }
    );

    // One that follows the pointer needs read_pointer as well, and says so in its manifest.
    let mut pointer_wasm = bg_wasm.clone();
    let module = pointer_wasm.bundle.as_mut().unwrap().wasm.as_mut().unwrap();
    let silent = serde_json::to_value(&*module).unwrap();
    assert!(silent.get("uses_pointer").is_none());
    module.uses_pointer = true;
    let told = serde_json::to_value(&*module).unwrap();
    assert_eq!(told["uses_pointer"], true);
    assert_eq!(
        serde_json::from_value::<BundleWasmModule>(told).unwrap(),
        *module
    );
    assert!(
        !serde_json::from_value::<BundleWasmModule>(silent)
            .unwrap()
            .uses_pointer
    );
    assert_eq!(
        pointer_wasm.required_built_in_permissions(),
        RequiredBuiltInPermissions {
            desktop: RequiredDesktopOperations {
                read_pointer: true,
                ..RequiredDesktopOperations::default()
            },
            bundle: RequiredBundlePermissions {
                read_pointer: true,
                read_screen: false,
                run_module: true,
                draw_overlay: false,
                deform_windows: false,
                link_controls: false,
                react_to_windows: false,
            },
        }
    );

    // One that bends windows and draws nothing names no layer, says so in its
    // manifest, and is granted bending windows on the desktop, whatever its name.
    let mut bending_wasm = bg_wasm.clone();
    let module = bending_wasm.bundle.as_mut().unwrap().wasm.as_mut().unwrap();
    assert!(serde_json::to_value(&*module)
        .unwrap()
        .get("deforms_windows")
        .is_none());
    module.deforms_windows = true;
    module.allowed_layers.clear();
    let told = serde_json::to_value(&*module).unwrap();
    assert_eq!(told["deforms_windows"], true);
    assert_eq!(
        serde_json::from_value::<BundleWasmModule>(told).unwrap(),
        *module
    );
    bending_wasm.bundle.as_ref().unwrap().validate().unwrap();
    assert_eq!(
        bending_wasm.required_built_in_permissions(),
        RequiredBuiltInPermissions {
            desktop: RequiredDesktopOperations {
                deform_windows: true,
                ..RequiredDesktopOperations::default()
            },
            bundle: RequiredBundlePermissions {
                read_pointer: false,
                read_screen: false,
                run_module: true,
                draw_overlay: false,
                deform_windows: true,
                link_controls: false,
                react_to_windows: false,
            },
        }
    );
    let mut renamed = bending_wasm.clone();
    renamed.name = "another-name".into();
    assert_eq!(
        renamed.required_built_in_permissions(),
        bending_wasm.required_built_in_permissions()
    );
    // Without bending windows, a module that names no layer does nothing at all.
    let mut idle = bending_wasm;
    idle.bundle
        .as_mut()
        .unwrap()
        .wasm
        .as_mut()
        .unwrap()
        .deforms_windows = false;
    assert!(idle.bundle.as_ref().unwrap().validate().is_err());

    // A module that decorates the panel bar's spare strip and title-bar room names no layer,
    // and asks for linking controls and reacting to windows, never an overlay or the pointer,
    // whatever its name.
    let mut slot_wasm = bg_wasm.clone();
    let module = slot_wasm.bundle.as_mut().unwrap().wasm.as_mut().unwrap();
    module.allowed_layers.clear();
    module.chrome_slots = vec![
        BundleChromeSlotKind::PanelBarSpare,
        BundleChromeSlotKind::WindowTitleSpare,
    ];
    slot_wasm.bundle.as_ref().unwrap().validate().unwrap();
    let slot_permissions = RequiredBuiltInPermissions {
        desktop: RequiredDesktopOperations {
            link_controls: true,
            react_to_windows: true,
            ..RequiredDesktopOperations::default()
        },
        bundle: RequiredBundlePermissions {
            read_pointer: false,
            read_screen: false,
            run_module: true,
            draw_overlay: false,
            deform_windows: false,
            link_controls: true,
            react_to_windows: true,
        },
    };
    assert_eq!(slot_wasm.required_built_in_permissions(), slot_permissions);
    let mut renamed = slot_wasm.clone();
    renamed.name = "escapement".into();
    assert_eq!(renamed.required_built_in_permissions(), slot_permissions);
    // Each slot asks only for its own permission; linking controls alone decorates nothing.
    for (slots, links, link_controls, react_to_windows) in [
        (
            vec![BundleChromeSlotKind::PanelBarSpare],
            false,
            true,
            false,
        ),
        (
            vec![BundleChromeSlotKind::WindowTitleSpare],
            false,
            false,
            true,
        ),
        (Vec::new(), true, true, false),
    ] {
        let mut one = bg_wasm.clone();
        let module = one.bundle.as_mut().unwrap().wasm.as_mut().unwrap();
        module.chrome_slots = slots;
        module.links_controls = links;
        let required = one.required_built_in_permissions();
        assert_eq!(required.bundle.link_controls, link_controls);
        assert_eq!(required.desktop.link_controls, link_controls);
        assert_eq!(required.bundle.react_to_windows, react_to_windows);
        assert_eq!(required.desktop.react_to_windows, react_to_windows);
        assert!(!required.bundle.draw_overlay && !required.bundle.read_pointer);
        assert!(!required.desktop.read_pointer);
    }

    // An overlay layer or screen_post material requires draw_overlay.
    let mut overlay_wasm = bg_wasm.clone();
    overlay_wasm
        .bundle
        .as_mut()
        .unwrap()
        .wasm
        .as_mut()
        .unwrap()
        .allowed_layers = vec![WasmDecorationLayer::AmbientForeground];
    assert!(overlay_wasm.required_bundle_permissions().draw_overlay);

    let mut screen_post = Theme::original();
    screen_post.name = "custom-screen-post".into();
    screen_post.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: Vec::new(),
        materials: vec![BundleMaterial {
            id: "post".into(),
            role: BundleMaterialRole::ScreenPost,
            wgsl_path: "materials/post.wgsl".into(),
            sha256: hash,
            ping_pong_id: None,
            ping_pong_format: None,
            ping_pong_scale: None,
            read_ping_pong_id: None,
            quality_cost: 1,
            kept_under_reduce_motion: false,
            uniforms: [0.0; 16],
            uses_clock: false,
            uses_pointer: false,
            uses_rain: false,
            reads_screen: false,
        }],
        wasm: None,
        accent: None,
        background_image: None,
        fonts: BundleFonts::default(),
    });
    assert_eq!(
        screen_post.required_built_in_permissions(),
        RequiredBuiltInPermissions {
            desktop: RequiredDesktopOperations::default(),
            bundle: RequiredBundlePermissions {
                read_pointer: false,
                read_screen: false,
                run_module: false,
                draw_overlay: true,
                deform_windows: false,
                link_controls: false,
                react_to_windows: false,
            },
        }
    );

    let mut reading_post = screen_post;
    reading_post.bundle.as_mut().unwrap().materials[0].reads_screen = true;
    assert_eq!(
        reading_post.required_built_in_permissions(),
        RequiredBuiltInPermissions {
            desktop: RequiredDesktopOperations::default(),
            bundle: RequiredBundlePermissions {
                read_pointer: false,
                read_screen: true,
                run_module: false,
                draw_overlay: true,
                deform_windows: false,
                link_controls: false,
                react_to_windows: false,
            },
        }
    );
}

/// The themes that bend windows do so in a module of their own, which names that it does; those
/// whose module draws nothing name no layer.
#[test]
fn shipped_themes_bend_windows_only_in_a_module_of_their_own() {
    for (name, follows_pointer, layers) in [
        ("sailcloth", true, &[][..]),
        ("concertina", true, &[]),
        ("conversation-pit", true, &[]),
        ("kintsugi", true, &[]),
        ("kohaku", true, &[]),
        ("paper", true, &[]),
        ("sci-fi", false, &[]),
        ("vitrail", true, &[WasmDecorationLayer::AmbientForeground]),
    ] {
        let theme = named(name).expect("a shipped theme parses");
        let module = theme
            .bundle
            .as_ref()
            .and_then(|bundle| bundle.wasm.as_ref());
        let module = module.expect("the bundle has a module");
        assert!(module.deforms_windows, "{name}");
        assert_eq!(module.uses_pointer, follows_pointer, "{name}");
        assert_eq!(module.allowed_layers, layers, "{name}");
        let required = theme.required_built_in_permissions();
        assert!(
            required.desktop.deform_windows && required.bundle.deform_windows,
            "{name}"
        );
        assert!(required.bundle.run_module, "{name}");
    }
}

/// These themes draw their backgrounds in a module of their own, so they ask for nothing but to
/// run it, and for the pointer where it follows one.
#[test]
fn themes_with_a_background_world_ask_only_to_run_their_module() {
    for (name, follows_pointer) in [
        ("drafting-room", false),
        ("letterpress", false),
        ("bobbin", false),
        ("marquetry", false),
        ("soundboard", true),
        ("hourglass", true),
        ("cyanotype", true),
        ("lantern-theatre", true),
        ("murmuration", false),
        ("night-freight", false),
        ("orangery", false),
        ("archipelago", false),
        ("lodestone", false),
        ("spectrum", false),
        ("tidepool", false),
    ] {
        let theme = named(name).expect("a shipped theme parses");
        let bundle = theme.bundle.as_ref().expect("the theme is packaged");
        let module = bundle.wasm.as_ref().expect("the bundle has a module");
        assert_eq!(module.origin, WasmOriginPolicy::BuiltIn, "{name}");
        assert_eq!(
            module.allowed_layers,
            [WasmDecorationLayer::Background],
            "{name}"
        );
        assert_eq!(
            theme.required_built_in_permissions(),
            RequiredBuiltInPermissions {
                desktop: RequiredDesktopOperations {
                    read_pointer: follows_pointer,
                    ..Default::default()
                },
                bundle: RequiredBundlePermissions {
                    run_module: true,
                    read_pointer: follows_pointer,
                    ..Default::default()
                },
            },
            "{name}"
        );
    }
}

/// Every shipped theme carries zero legacy `motion.*.effect` blocks and zero retired shell
/// `flourish` fields in raw JSON, and every bundled `WindowEffect` material matches the
/// transitions referencing it.
#[test]
fn no_shipped_window_transition_relies_on_a_library_effect_alone() {
    let mut materials = 0;
    for shipped in SHIPPED {
        let raw: Value = serde_json::from_str(shipped.file).expect("shipped theme JSON");
        assert!(
            !shipped.file.contains("\"flourish\""),
            "{}'s raw theme.json names a retired flourish anywhere",
            shipped.name
        );
        if let Some(motion_obj) = raw.get("motion").and_then(Value::as_object) {
            for (slot, transition) in motion_obj {
                assert!(
                    transition
                        .as_object()
                        .is_none_or(|obj| !obj.contains_key("effect")),
                    "{}'s raw theme.json still carries retired motion.{slot}.effect",
                    shipped.name
                );
                assert!(
                    transition
                        .as_object()
                        .is_none_or(|obj| !obj.contains_key("flourish")),
                    "{}'s raw theme.json still carries a retired motion.{slot}.flourish",
                    shipped.name
                );
            }
        }
        let theme = named(shipped.name).expect("a shipped theme parses");
        let motion = &theme.motion;
        // Validation already holds every reference to a window_effect material of the bundle;
        // a window effect no transition runs would only cost its preparation.
        let referenced: BTreeSet<String> = motion
            .effect_materials()
            .map(|(_, material)| material.id.as_str().to_owned())
            .collect();
        let bundled: BTreeSet<String> = theme
            .bundle
            .iter()
            .flat_map(|bundle| &bundle.materials)
            .filter(|material| material.role == BundleMaterialRole::WindowEffect)
            .map(|material| material.id.clone())
            .collect();
        assert_eq!(
            referenced, bundled,
            "{}'s window effects and its transitions name the same materials",
            theme.name
        );
        materials += bundled.len();
    }
    assert!(materials > 0, "shipped themes draw windows through effects");
}

/// A window's effect reads its own window without asking; reading what stands behind it is
/// seeing the screen.
#[test]
fn a_window_effect_asks_for_the_screen_only_when_it_reads_behind_its_window() {
    let mut theme = named("paper").expect("Paper ships");
    let before = theme.required_bundle_permissions();
    assert!(!before.read_screen, "Paper's fire reads only its window");
    assert!(!before.draw_overlay);
    let material = theme
        .bundle
        .as_mut()
        .expect("Paper carries a bundle")
        .materials
        .iter_mut()
        .find(|material| material.role == BundleMaterialRole::WindowEffect)
        .expect("Paper draws windows through an effect");
    material.reads_screen = true;
    assert_eq!(theme.validate(), Ok(()));
    assert!(theme.required_bundle_permissions().read_screen);
    assert!(theme.required_built_in_permissions().bundle.read_screen);
}

/// Every shipped theme but Original, which alone may be drawn by what the engine knows.
fn themes_that_write_their_own() -> impl Iterator<Item = Theme> {
    SHIPPED[1..].iter().map(|shipped| {
        Theme::parse(shipped.file).unwrap_or_else(|error| panic!("{}: {error}", shipped.name))
    })
}

/// An app reading a published theme passes over what it cannot read. None of what a shipped theme
/// writes down may be among that.
#[test]
fn a_published_shipped_theme_keeps_every_layer_it_writes_down() {
    for theme in themes_that_write_their_own() {
        let published = Published {
            accent: Accent::ORIGINAL,
            theme,
        };
        let bytes = published.to_bytes().expect("publishable");
        assert!(bytes.len() as u64 <= MAX_PUBLISHED_BYTES);
        let read = Published::read(&bytes).expect("read back").theme;
        let written = published.theme;
        let name = &written.name;
        assert_eq!(read.skin_recipes, written.skin_recipes, "{name}");
        assert_eq!(read.layout, written.layout, "{name}");
        assert_eq!(read.scenes, written.scenes, "{name}");
        assert_eq!(read.icons, written.icons, "{name}");
        assert_eq!(read.reactions, written.reactions, "{name}");
        assert_eq!(read.particles, written.particles, "{name}");
    }
}

/// An author starts from a shipped theme, so each is within what a theme of theirs may weigh.
#[test]
fn every_shipped_theme_file_is_one_an_author_could_ship() {
    for shipped in SHIPPED {
        assert!(
            shipped.file.len() <= repository::MAX_THEME_BYTES,
            "{} is {} bytes; a theme file may be {}",
            shipped.name,
            shipped.file.len(),
            repository::MAX_THEME_BYTES
        );
    }
}

/// The asset repository these tests install themes from, and the commit they are installed at.
const REPOSITORY: &str = "arch-probes";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// A home directory of one test's own, gone however the test ends.
struct ProbeHome(PathBuf);

impl ProbeHome {
    fn new(test: &str) -> Self {
        let home = std::env::temp_dir().join(format!("seeddesk-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        Self(home)
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().expect("a file stands in a folder"))
            .expect("the folder is made");
        seeddesk_atomic_file::write(path, bytes).expect("the file is written");
    }
}

impl Drop for ProbeHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `theme` as an asset repository may write it: only SeedDesk's own themes may say that their
/// module is built into SeedDesk, so an author names the source theirs is built from and the
/// module's own digest, which a module compiled along with SeedDesk leaves out.
fn with_an_external_module(mut theme: Value) -> Value {
    if let Some(origin) = theme.pointer_mut("/bundle/wasm/origin") {
        *origin = json!({
            "kind": "hermetic_source_build",
            "source_manifest": "wasm/Cargo.toml",
            "toolchain_pin": "rust 1.95.0 wasm32-unknown-unknown",
            "source_sha256": "0".repeat(64),
        });
        let digest = &mut theme["bundle"]["wasm"]["sha256"];
        if digest.as_str().unwrap_or_default().is_empty() {
            *digest = "0".repeat(64).into();
        }
    }
    theme
}

/// No fewer path commands than `d` holds, each being written with at least one letter or digit.
const MOST_PATH_COMMANDS: SvgPathCommands = |d, most| {
    let commands = d.bytes().filter(u8::is_ascii_alphanumeric).count();
    if commands > most {
        return Err(format!("the path may hold more than {most} commands"));
    }
    Ok(commands)
};

/// Holds every file `theme` declares to what an external repository's may weigh, the least any
/// theme is allowed, reading each from the package installed under `home`. Returns what the
/// package lacks.
fn check_external_files(home: &Path, id: &str, theme: &Theme) -> Vec<String> {
    let Some(bundle) = &theme.bundle else {
        return Vec::new();
    };
    assert!(!repository::is_co_dev_repository(home, REPOSITORY));
    let source = BundleFileSource::Repository {
        repository: REPOSITORY.into(),
        id: id.into(),
        commit: COMMIT.into(),
        preview: false,
    };
    let reference = repository::reference(REPOSITORY, id).expect("a reference");
    let mut tracker = BundleBudgetTracker::new(budgets_for_trust(
        WasmTrustContext::for_repository_theme(false, None, false),
    ));
    for asset in &bundle.assets {
        let (bytes, budgets) = read_verified_bundle_file(
            &reference,
            &source,
            &asset.path,
            &asset.sha256,
            asset.max_bytes,
            asset.kind,
            Some(home),
        )
        .unwrap_or_else(|error| panic!("{id}: {error}"));
        assert_eq!(budgets, *tracker.budgets());
        tracker
            .add_bundle_asset(asset.kind, &bytes, MOST_PATH_COMMANDS)
            .unwrap_or_else(|error| panic!("{id}: {:?}: {error}", asset.path));
    }
    let package = repository::bundle_dir(home, REPOSITORY, id, COMMIT);
    for material in &bundle.materials {
        let wgsl = std::fs::read(package.join(&material.wgsl_path))
            .unwrap_or_else(|error| panic!("{id}: {:?}: {error}", material.wgsl_path));
        assert!(wgsl.len() as u64 <= bundle::MAX_MATERIAL_WGSL_BYTES);
        assert_eq!(sha256_hex(&wgsl), material.sha256, "{id}: {}", material.id);
    }
    bundle
        .wasm
        .iter()
        .map(|module| module.path.clone())
        .filter(|path| !package.join(path).is_file())
        .collect()
}

/// Where two themes differ, told by field: whole, each is far too long to compare by eye.
fn differing_fields(one: &Theme, other: &Theme) -> Vec<String> {
    fn walk(at: &str, one: &Value, other: &Value, found: &mut Vec<String>) {
        if let (Value::Object(one), Value::Object(other)) = (one, other) {
            for key in one.keys().chain(other.keys()).collect::<BTreeSet<_>>() {
                let [one, other] = [one, other].map(|map| map.get(key).unwrap_or(&Value::Null));
                walk(&format!("{at}/{key}"), one, other, found);
            }
        } else if one != other {
            found.push(at.to_owned());
        }
    }
    let mut found = Vec::new();
    let [one_written, other_written] =
        [one, other].map(|theme| serde_json::to_value(theme).expect("a theme serialises"));
    walk("", &one_written, &other_written, &mut found);
    if found.is_empty() && one != other {
        found.push("a field no file writes".into());
    }
    found
}

/// Every shipped theme, moved into an asset repository under a name nothing knows, installs,
/// reads, publishes and asks for permissions as it does built in.
#[test]
fn every_shipped_theme_installs_from_an_external_repository_under_an_unknown_name() {
    let home = ProbeHome::new("external-parity");
    let home = home.0.as_path();
    let mut installed = repository::RepositoryThemes::default();
    let mut expected = Vec::new();
    for (index, shipped) in SHIPPED.iter().enumerate() {
        let id = format!("ext-probe-{index}");
        assert!(named(&id).is_none(), "nothing knows {id}");

        let mut package: Value = serde_json::from_str(shipped.file).expect("a theme file is JSON");
        package["name"] = id.as_str().into();
        let package = with_an_external_module(package);
        let folder = repository::bundle_dir(home, REPOSITORY, &id, COMMIT);
        let manifest = folder.join(repository::BUNDLE_MANIFEST_FILE);
        ProbeHome::write(&manifest, package.to_string().as_bytes());
        for (path, bytes) in shipped_bundle_files(shipped.name) {
            ProbeHome::write(&folder.join(path), bytes);
        }

        let written = std::fs::read_to_string(&manifest).expect("the theme is read back");
        let external = repository::validate_theme(&id, &written)
            .unwrap_or_else(|error| panic!("{}: {error}", shipped.name));

        // The renderer makes the module a built-in theme declares; nothing else may be missing.
        let made_by_seeddesk = external.bundle.iter().filter_map(|bundle| {
            let module = bundle.wasm.as_ref()?;
            shipped_bundle_file(shipped.name, &module.path)
                .is_none()
                .then(|| module.path.clone())
        });
        assert_eq!(
            check_external_files(home, &id, &external),
            made_by_seeddesk.collect::<Vec<_>>(),
            "{}",
            shipped.name
        );

        let built_in = Theme::parse(shipped.file).expect("a shipped theme parses");
        assert_eq!(
            external.required_built_in_permissions(),
            built_in.required_built_in_permissions(),
            "{}",
            shipped.name
        );
        let mut known = built_in;
        known.name.clone_from(&id);
        if let Some(module) = known
            .bundle
            .as_mut()
            .and_then(|bundle| bundle.wasm.as_mut())
        {
            assert_eq!(module.origin, WasmOriginPolicy::BuiltIn);
            let read = external.bundle.as_ref().and_then(|read| read.wasm.as_ref());
            let read = read.expect("the module is kept");
            module.origin = read.origin.clone();
            if module.sha256.is_empty() {
                module.sha256.clone_from(&read.sha256);
            }
        }
        for accent in ACCENTS {
            assert_eq!(
                external.clone().resolved(accent),
                known.clone().resolved(accent),
                "{} with {accent:?}",
                shipped.name
            );
        }
        assert_eq!(external, known, "{}", shipped.name);

        installed.themes.push(repository::RepositoryTheme {
            repository: REPOSITORY.into(),
            id: id.clone(),
            commit: COMMIT.into(),
            request: None,
            theme: external,
        });
        expected.push((shipped.name, id, known));
    }

    ProbeHome::write(
        &repository::repository_list_path(home),
        json!({"schema": 2, "repositories": [{
            "name": REPOSITORY,
            "url": "https://example.invalid/arch-probes.git",
            "trust": "external",
            "approved_commit": COMMIT,
        }]})
        .to_string()
        .as_bytes(),
    );
    ProbeHome::write(
        &repository::catalogue_path(home),
        &installed.to_bytes().expect("the catalogue takes them all"),
    );
    let mut catalogue = repository::CatalogueCache::new(home.to_path_buf());
    catalogue.refresh();
    assert_eq!(catalogue.error(), None);
    let offered = catalogue.snapshot();
    for (shipped, id, mut known) in expected {
        known.name = repository::reference(REPOSITORY, &id).expect("a reference");
        let theme = offered.resolve(&known.name).expect("the theme is offered");
        assert_eq!(theme, known, "{shipped}");

        // What the desktop and every app read of it. A published theme leaves its bundle to the
        // catalogue, and nothing else.
        let read = |theme: Theme| {
            let accent = Accent::ORIGINAL;
            let bytes = Published { accent, theme }.to_bytes().expect("publishable");
            Published::read(&bytes).expect("read back").theme
        };
        let mut from_built_in = read(named(shipped).expect("a shipped theme parses"));
        from_built_in.name.clone_from(&known.name);
        from_built_in.bundle = None;
        let differing = differing_fields(&read(theme), &from_built_in);
        assert_eq!(differing, [""; 0], "{shipped} as it is read");
    }
}

/// Whether a built-in theme and an external one each take what `theme` declares, which must be
/// one answer, given for one reason.
fn judged(what: &str, theme: &Value) -> Result<(), String> {
    const NAME: &str = "arch-probe-limits";
    // Where in the file a value stands differs with the module's origin.
    let reason = |error: String| error.split(" at line ").next().unwrap_or("").to_owned();
    let mut theme = theme.clone();
    theme["name"] = NAME.into();
    let built_in = Theme::parse(&theme.to_string()).map(drop).map_err(reason);

    let theme = with_an_external_module(theme);
    let external = repository::validate_theme(NAME, &theme.to_string());
    assert_eq!(external.map(drop).map_err(reason), built_in, "{what}");
    let catalogue = json!({"schema": repository::CATALOGUE_SCHEMA, "themes": [{
        "repository": REPOSITORY, "id": NAME, "commit": COMMIT, "theme": theme,
    }]});
    assert_eq!(
        repository::RepositoryThemes::read(catalogue.to_string().as_bytes()).is_ok(),
        built_in.is_ok(),
        "{what} in the catalogue"
    );
    built_in
}

#[track_caller]
fn taken_by_both(what: &str, theme: &Value) {
    assert_eq!(judged(what, theme), Ok(()), "{what}");
}

#[track_caller]
fn refused_by_both(what: &str, theme: &Value, reason: &str) {
    let refusal = judged(what, theme).expect_err(what);
    assert!(refusal.contains(reason), "{what}: {refusal}");
}

const ASSET_KINDS: [BundleAssetKind; 8] = [
    BundleAssetKind::Font,
    BundleAssetKind::Svg,
    BundleAssetKind::Texture,
    BundleAssetKind::NormalMap,
    BundleAssetKind::RoughnessMap,
    BundleAssetKind::Mesh3d,
    BundleAssetKind::Audio,
    BundleAssetKind::Text,
];
const LAYERS: [WasmDecorationLayer; 3] = [
    WasmDecorationLayer::Background,
    WasmDecorationLayer::WindowChromeDecoration,
    WasmDecorationLayer::AmbientForeground,
];
const ROLES: [BundleMaterialRole; 5] = [
    BundleMaterialRole::ScreenPost,
    BundleMaterialRole::LivingBackground,
    BundleMaterialRole::WindowEffect,
    BundleMaterialRole::SurfaceMaterial,
    BundleMaterialRole::PingPongSim,
];

/// Whether a material of `role` may read the screen. Naming every role, kind and layer here stops
/// a new one from compiling until it joins the lists above.
const fn may_read_the_screen(role: BundleMaterialRole) -> bool {
    match role {
        BundleMaterialRole::ScreenPost | BundleMaterialRole::WindowEffect => true,
        BundleMaterialRole::LivingBackground
        | BundleMaterialRole::SurfaceMaterial
        | BundleMaterialRole::PingPongSim => false,
    }
}
const fn kind_at(kind: BundleAssetKind) -> usize {
    match kind {
        BundleAssetKind::Font => 0,
        BundleAssetKind::Svg => 1,
        BundleAssetKind::Texture => 2,
        BundleAssetKind::NormalMap => 3,
        BundleAssetKind::RoughnessMap => 4,
        BundleAssetKind::Mesh3d => 5,
        BundleAssetKind::Audio => 6,
        BundleAssetKind::Text => 7,
    }
}
const fn layer_at(layer: WasmDecorationLayer) -> usize {
    match layer {
        WasmDecorationLayer::Background => 0,
        WasmDecorationLayer::WindowChromeDecoration => 1,
        WasmDecorationLayer::AmbientForeground => 2,
    }
}

/// Original carrying a bundle of `assets`, `materials` and a module changed by `module`.
fn bundled(assets: Vec<Value>, materials: Vec<Value>, module: Value) -> Value {
    let mut theme = serde_json::to_value(Theme::original()).expect("Original serialises");
    let mut wasm = json!({
        "path": "wasm/decor.wasm",
        "sha256": "0".repeat(64),
        "max_fuel_per_frame": 1,
        "max_memory_bytes": bundle::WASM_PAGE_BYTES,
        "origin": {"kind": "built_in"},
        "allowed_layers": ["background"],
    });
    let Value::Object(module) = module else {
        panic!("a module is changed field by field");
    };
    for (field, value) in module {
        wasm[field] = value;
    }
    theme["bundle"] = json!({
        "bundle_schema": BUNDLE_SCHEMA, "assets": assets, "materials": materials, "wasm": wasm,
    });
    theme
}

fn assets(kind: BundleAssetKind, sizes: &[u64]) -> Vec<Value> {
    let asset = |(index, max_bytes): (usize, &u64)| {
        json!({
            "id": format!("file-{index}"), "kind": kind, "path": format!("assets/{index}"),
            "sha256": "0".repeat(64), "max_bytes": max_bytes,
        })
    };
    sizes.iter().enumerate().map(asset).collect()
}

fn material(index: usize, role: BundleMaterialRole) -> Value {
    let mut material = json!({
        "id": format!("material-{index}"), "role": role,
        "wgsl_path": format!("materials/{index}.wgsl"), "sha256": "0".repeat(64),
    });
    if role == BundleMaterialRole::PingPongSim {
        // Buffers are numbered from 1.
        material["ping_pong_id"] = (index + 1).into();
    }
    material
}

/// Built-in themes may be granted more than external ones, but may not declare more: the same
/// files, shaders, module and layers are taken from both, up to the same limits. How much of a
/// declared file is then decoded is [`budgets_for_trust`]'s to say, which holds a repository the
/// person has not vouched for to less; every shipped theme keeps within that too.
#[test]
fn built_in_and_external_bundles_declare_the_same_things_within_the_same_limits() {
    for (index, kind) in ASSET_KINDS.into_iter().enumerate() {
        assert_eq!(kind_at(kind), index);
        let most = kind.max_allowed_bytes();
        let of = |size| bundled(assets(kind, &[size]), vec![], json!({}));
        taken_by_both(kind.described(), &of(most));
        refused_by_both(kind.described(), &of(most + 1), "must allow between");
        refused_by_both(kind.described(), &of(0), "must allow between");
    }
    let of = |kind, sizes: &[u64]| bundled(assets(kind, sizes), vec![], json!({}));
    let count = bundle::MAX_BUNDLE_ASSETS;
    let texture = BundleAssetKind::Texture;
    taken_by_both("the most files", &of(texture, &vec![1; count]));
    refused_by_both(
        "a file too many",
        &of(texture, &vec![1; count + 1]),
        "may list at most",
    );
    for (kind, total, reason) in [
        (texture, bundle::MAX_BUNDLE_TOTAL_BYTES, "files together"),
        (
            BundleAssetKind::Text,
            bundle::MAX_BUNDLE_TEXT_BYTES,
            "text documents together",
        ),
    ] {
        let most = kind.max_allowed_bytes();
        assert_eq!(total % most, 0);
        let mut sizes = vec![most; usize::try_from(total / most).expect("a few files")];
        taken_by_both(reason, &of(kind, &sizes));
        sizes.push(1);
        refused_by_both(reason, &of(kind, &sizes), reason);
    }

    for role in ROLES {
        let what = format!("{role:?}");
        let mut one = material(0, role);
        taken_by_both(&what, &bundled(vec![], vec![one.clone()], json!({})));
        one["reads_screen"] = true.into();
        let reading = bundled(vec![], vec![one], json!({}));
        if may_read_the_screen(role) {
            taken_by_both(&what, &reading);
        } else {
            refused_by_both(&what, &reading, "reads_screen");
        }
        let mut many: Vec<Value> = (0..bundle::MAX_BUNDLE_MATERIALS)
            .map(|index| material(index, role))
            .collect();
        taken_by_both(&what, &bundled(vec![], many.clone(), json!({})));
        many.push(material(many.len(), role));
        let many = bundled(vec![], many, json!({}));
        refused_by_both(&what, &many, "may list at most");
    }
    // Not even a built-in theme may pass its shader off as the engine's own.
    let mut reserved = material(0, BundleMaterialRole::ScreenPost);
    reserved["id"] = format!("{}glow", bundle::RESERVED_MATERIAL_PREFIX).into();
    refused_by_both(
        "an engine material",
        &bundled(vec![], vec![reserved], json!({})),
        "keeps for its own materials",
    );

    let module = |change| bundled(vec![], vec![], change);
    for (index, layer) in LAYERS.into_iter().enumerate() {
        assert_eq!(layer_at(layer), index);
        taken_by_both(
            &format!("{layer:?}"),
            &module(json!({"allowed_layers": [layer]})),
        );
    }
    taken_by_both("every layer", &module(json!({"allowed_layers": LAYERS})));
    for (what, layers) in [("no layer", json!([])), ("a lock screen", json!(["lock"]))] {
        let refused = module(json!({"allowed_layers": layers}));
        assert!(judged(what, &refused).is_err(), "{what}");
    }
    let (fuel, memory) = (
        bundle::MAX_WASM_FUEL_PER_FRAME,
        bundle::MAX_WASM_MEMORY_BYTES,
    );
    taken_by_both(
        "the most fuel",
        &module(json!({"max_fuel_per_frame": fuel})),
    );
    taken_by_both(
        "the most memory",
        &module(json!({"max_memory_bytes": memory})),
    );
    for fuel in [0, fuel + 1] {
        let refused = module(json!({"max_fuel_per_frame": fuel}));
        refused_by_both("fuel", &refused, "fuel per frame");
    }
    for memory in [0, memory + 1, memory + bundle::WASM_PAGE_BYTES] {
        let refused = module(json!({"max_memory_bytes": memory}));
        refused_by_both("memory", &refused, "limit its memory");
    }
}

/// `list` grown to hold `count` entries, its first one over again.
fn repeated(list: &mut Value, count: usize) {
    let first = list[0].clone();
    assert!(!first.is_null(), "there is an entry to repeat");
    *list = vec![first; count].into();
}

/// The same of what a theme draws without a bundle: the recipes, scenes, pointers, reactions,
/// particles and layouts of every theme are held to one set of limits.
#[test]
fn built_in_and_external_themes_write_their_own_looks_within_the_same_limits() {
    type Change = fn(&mut Value);
    let theme = themes_that_write_their_own()
        .find(|theme| {
            let written = theme.icons.pointer.pack.is_some()
                && theme.scenes.unlock.is_some()
                && theme.reactions.notification.is_some()
                && !theme.particles.sprites.is_empty()
                && theme.skin_recipes.get(skin::Kind::Button).is_some();
            written
        })
        .expect("a shipped theme writes down every layer");
    let theme = serde_json::to_value(theme).expect("a theme serialises");
    let taken: [(&str, Change); 4] = [
        ("the theme itself", |_| {}),
        ("the longest scene", |theme| {
            theme["scenes"]["unlock"]["duration_ms"] = scenes::MAX_SCENE_MS.into();
        }),
        ("the longest reaction", |theme| {
            theme["reactions"]["notification"]["duration_ms"] = reactions::MAX_REACTION_MS.into();
        }),
        ("a layout of its own", |theme| {
            theme["layout"] = json!({"title_bar": {"buttons_side": "left"}});
        }),
    ];
    for (what, change) in taken {
        let mut theme = theme.clone();
        change(&mut theme);
        taken_by_both(what, &theme);
    }
    let refused: [(&str, Change); 7] = [
        ("a scene runs", |theme| {
            theme["scenes"]["unlock"]["duration_ms"] = (scenes::MAX_SCENE_MS + 1).into();
        }),
        ("must play for", |theme| {
            theme["reactions"]["notification"]["duration_ms"] =
                (reactions::MAX_REACTION_MS + 1).into();
        }),
        ("particle emitters", |theme| {
            let emitters = &mut theme["particles"]["window_open"];
            repeated(emitters, particles::MAX_EMITTERS_PER_EVENT + 1);
        }),
        ("custom sprites", |theme| {
            let sprites = theme["particles"]["sprites"].as_object_mut();
            let sprites = sprites.expect("the theme has sprites");
            let sprite = sprites.values().next().expect("a sprite").clone();
            for index in 0..=particles::MAX_CUSTOM_SPRITES {
                sprites.insert(format!("sprite-{index}"), sprite.clone());
            }
        }),
        ("at most", |theme| {
            let ops = &mut theme["skin_recipes"]["button"]["ops"];
            repeated(ops, skin::recipe::MAX_OPS + 1);
        }),
        ("shape", |theme| {
            let shapes = &mut theme["icons"]["pointer"]["pack"]["roles"]["arrow"]["shapes"];
            repeated(shapes, 1_000);
        }),
        ("each once", |theme| {
            theme["layout"] = json!({"bar": {"section_order": ["status", "status", "status"]}});
        }),
    ];
    for (reason, change) in refused {
        let mut theme = theme.clone();
        change(&mut theme);
        refused_by_both(reason, &theme, reason);
    }
}

/// The text of the string literal `code` begins with, as it is written, and what follows it.
fn string_literal(code: &str) -> Option<(&str, &str)> {
    let after_prefix = code.strip_prefix(['b', 'c']).unwrap_or(code);
    if let Some(raw) = after_prefix.strip_prefix('r') {
        let text = raw.trim_start_matches('#');
        let end = format!("\"{}", &raw[..raw.len() - text.len()]);
        return text.strip_prefix('"')?.split_once(&end);
    }
    let text = after_prefix.strip_prefix('"')?;
    let mut escaped = false;
    let end = text.find(|next: char| {
        let ends = next == '"' && !escaped;
        escaped = next == '\\' && !escaped;
        ends
    })?;
    Some((&text[..end], &text[end + 1..]))
}

/// What follows the block comment `code` begins with; one may hold others.
fn after_block_comment(code: &str) -> &str {
    let mut open = 0_usize;
    let mut rest = code;
    while let Some(next) = rest.chars().next() {
        if let Some(inner) = rest.strip_prefix("/*") {
            open += 1;
            rest = inner;
        } else if let Some(outer) = rest.strip_prefix("*/") {
            open -= 1;
            rest = outer;
            if open == 0 {
                break;
            }
        } else {
            rest = &rest[next.len_utf8()..];
        }
    }
    rest
}

/// The string literals of `source` that a build without tests compiles: none from a comment, nor
/// from what `#[cfg(test)]` marks. That ends with its braces, or at a `;` or `,` outside any
/// bracket; where this reads too little of it, a literal is told that need not be, never missed.
fn runtime_literals(source: &str) -> Vec<&str> {
    const TEST_ONLY: &str = "#[cfg(test)]";
    let mut literals = Vec::new();
    // The brackets open in the marked item being passed over.
    let mut passing_over: Option<usize> = None;
    let mut rest = source;
    while let Some(next) = rest.chars().next() {
        if let Some(item) = rest.strip_prefix(TEST_ONLY) {
            passing_over = passing_over.or(Some(0));
            rest = item;
            continue;
        }
        if rest.starts_with("//") {
            rest = rest.find('\n').map_or("", |end| &rest[end..]);
            continue;
        }
        if rest.starts_with("/*") {
            rest = after_block_comment(rest);
            continue;
        }
        if let Some((literal, after)) = string_literal(rest) {
            if passing_over.is_none() {
                literals.push(literal);
            }
            rest = after;
            continue;
        }
        if let Some(character) = rest.strip_prefix('\'') {
            // `'"'` and `'\''` hold a quote; a lifetime has no closing one.
            let mut inside = character.chars();
            let first = inside.next();
            if first == Some('\\') {
                inside.next();
                rest = inside
                    .as_str()
                    .split_once('\'')
                    .map_or("", |(_, after)| after);
                continue;
            }
            rest = inside.as_str().strip_prefix('\'').unwrap_or(character);
            continue;
        }
        if let Some(open) = passing_over {
            passing_over = match next {
                '(' | '[' | '{' => Some(open + 1),
                ')' | ']' | '}' if open == 0 => None,
                '}' if open == 1 => None,
                ')' | ']' | '}' => Some(open - 1),
                ';' | ',' if open == 0 => None,
                _ => Some(open),
            };
        }
        rest = &rest[next.len_utf8()..];
    }
    literals
}

#[test]
fn runtime_literals_leave_out_comments_and_tests_and_nothing_else() {
    let source = r##"
        //! "module doc"
        const A: &str = "a \" quote"; // "line comment"
        /* "block" /* "nested" */ "still" */
        fn first<'a>(x: &'a str) -> char { let _ = ('"', '\'', '\u{22}', "b"); '"' }
        #[cfg(test)]
        #[path = "elsewhere.rs"]
        mod outside;
        struct S { #[cfg(test)] work: [&'static str; 2], shown: &'static str }
        #[cfg(test)]
        fn helper(one: u8, two: u8) -> [u8; 2] { let _ = "test {"; [one, two] }
        const C: &str = r#"c "raw" text"#;
        const D: &[u8] = b"d";
        #[cfg(test)]
        mod tests { const T: &str = "in tests"; fn f() { g("}"); } }
        const E: &str = r"e\";
    "##;
    assert_eq!(
        runtime_literals(source),
        ["a \\\" quote", "b", "c \"raw\" text", "d", "e\\"]
    );
}

/// Every source file below `folder` that is not a test's alone, by its path in `root`.
fn runtime_sources(root: &Path, folder: &Path, found: &mut BTreeMap<String, String>) {
    for entry in std::fs::read_dir(folder).expect("a folder of the crate's sources") {
        let path = entry.expect("an entry of the crate's sources").path();
        let name = path.file_name().and_then(|name| name.to_str());
        let name = name.expect("a UTF-8 name");
        if path.is_dir() {
            if name == "tests" {
                continue;
            }
            runtime_sources(root, &path, found);
        } else if name.ends_with(".rs")
            && !name.ends_with("tests.rs")
            && !name.ends_with("_test.rs")
        {
            let within = path.strip_prefix(root).expect("a file of the crate");
            let within = within.to_str().expect("a UTF-8 path").to_owned();
            let source = std::fs::read_to_string(&path).expect("a source file is text");
            found.insert(within, source);
        }
    }
}

/// The engine reads themes; it knows none but Original by name.
#[test]
fn no_engine_source_names_a_shipped_theme() {
    const READS_THEMES: [&str; 14] = [
        "build.rs",
        "src/appearance/skin/recipe.rs",
        "src/appearance/theme.rs",
        "src/appearance/theme/bundle.rs",
        "src/appearance/theme/bundle_assets.rs",
        "src/appearance/theme/bundle_fonts.rs",
        "src/appearance/theme/cursor_pack/cursor_pack.rs",
        "src/appearance/theme/layout.rs",
        "src/appearance/theme/particle_sprites/particle_sprites.rs",
        "src/appearance/theme/reactions/recipe.rs",
        "src/appearance/theme/repository.rs",
        "src/appearance/theme/scenes/timeline.rs",
        "src/appearance/theme/shipped.rs",
        "src/appearance/theme/shipped_discovery.rs",
    ];
    let krate = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sources = BTreeMap::new();
    let build = std::fs::read_to_string(krate.join("build.rs")).expect("the build script");
    sources.insert("build.rs".to_owned(), build);
    runtime_sources(krate, &krate.join("src/appearance"), &mut sources);
    for file in ["src/appearance.rs", "src/lib.rs", "src/theme_check.rs"] {
        let source = std::fs::read_to_string(krate.join(file)).expect("a source file is text");
        sources.insert(file.to_owned(), source);
    }
    for file in READS_THEMES {
        assert!(sources.contains_key(file), "{file} is looked through");
    }

    let themes: BTreeSet<&str> = SHIPPED[1..].iter().map(|theme| theme.name).collect();
    let mut naming: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (file, source) in &sources {
        for literal in runtime_literals(source) {
            // A path or a sentence names a theme as well as a bare name does.
            for word in literal.split(|c: char| !(c.is_ascii_alphanumeric() || "-_".contains(c))) {
                if themes.contains(word) {
                    naming.entry(file).or_default().insert(word);
                }
            }
        }
    }
    assert!(naming.is_empty(), "{naming:?}");
}

/// `seeddesk-appearance`'s shipped-theme directory scanner cleanly discovers, parses, and
/// validates a themes directory containing ONLY `original.json` (zero other themes).
#[test]
fn original_only_themes_dir_discovers_parses_and_validates() {
    let home = ProbeHome::new("original-only-discovery");
    let themes_dir = home.0.join("themes");
    ProbeHome::write(
        &themes_dir.join("original.json"),
        SHIPPED[0].file.as_bytes(),
    );

    let discovered = shipped_discovery::scan_themes_dir(&themes_dir)
        .expect("Original-only themes directory must scan cleanly");
    assert_eq!(discovered.themes.len(), 1);
    assert_eq!(discovered.themes[0].name, ORIGINAL_NAME);
    assert!(discovered.bundle_files.is_empty());

    let parsed = Theme::parse(&discovered.themes[0].text).expect("Original parses");
    assert_eq!(parsed.name, ORIGINAL_NAME);
    assert_eq!(parsed.validate(), Ok(()));
    assert!(parsed.bundle.is_none());
    assert!(parsed.required_built_in_permissions().is_empty());
    assert_eq!(
        readability_problems(&parsed.resolved(Accent::ORIGINAL)),
        [""; 0]
    );
}

/// Rule 2 drop-in discovery in `seeddesk-appearance`: dropping a brand-new packaged theme
/// `cobalt-dropin/{theme.json, materials/bg.wgsl, wasm-src/lib.rs}` beside `original.json`
/// auto-discovers its manifest and WGSL sidecar while skipping `wasm-src/`, requiring zero Rust
/// edits or manual registration.
#[test]
fn unknown_drop_in_theme_dir_discovers_without_rust_registration() {
    const DROPIN_NAME: &str = "cobalt-dropin";
    assert!(
        named(DROPIN_NAME).is_none(),
        "drop-in name must not be registered in SHIPPED"
    );

    let home = ProbeHome::new("cobalt-dropin-discovery");
    let themes_dir = home.0.join("themes");
    ProbeHome::write(
        &themes_dir.join("original.json"),
        SHIPPED[0].file.as_bytes(),
    );

    let wgsl = b"// minimal WGSL placeholder for discovery check\n";
    let wgsl_sha = sha256_hex(wgsl);
    let mut dropin: Value = serde_json::from_str(SHIPPED[0].file).expect("Original JSON");
    dropin["name"] = DROPIN_NAME.into();
    dropin["label"] = "Cobalt Drop-In".into();
    dropin["bundle"] = json!({
        "bundle_schema": BUNDLE_SCHEMA,
        "assets": [],
        "materials": [{
            "id": "cobalt-bg",
            "role": "living_background",
            "wgsl_path": "materials/bg.wgsl",
            "sha256": wgsl_sha,
            "quality_cost": 2,
            "kept_under_reduce_motion": true,
            "uniforms": [0.05, 0.12, 0.22, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        }],
        "wasm": {
            "path": "wasm/cobalt-dropin.wasm",
            "sha256": "",
            "max_fuel_per_frame": 500_000,
            "max_memory_bytes": 4 * bundle::WASM_PAGE_BYTES,
            "origin": { "kind": "built_in" },
            "allowed_layers": ["background"],
        }
    });

    let pkg_dir = themes_dir.join(DROPIN_NAME);
    ProbeHome::write(&pkg_dir.join("theme.json"), dropin.to_string().as_bytes());
    ProbeHome::write(&pkg_dir.join("materials/bg.wgsl"), wgsl);
    ProbeHome::write(&pkg_dir.join("wasm-src/lib.rs"), b"#![no_std]\n");
    ProbeHome::write(&pkg_dir.join("tjm.json"), b"{}\n");

    let discovered = shipped_discovery::scan_themes_dir(&themes_dir)
        .expect("drop-in themes directory must scan cleanly");
    let names: Vec<&str> = discovered.themes.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, [ORIGINAL_NAME, DROPIN_NAME]);

    let sidecars = discovered
        .bundle_files
        .get(DROPIN_NAME)
        .expect("drop-in package carries auto-discovered sidecar files");
    assert_eq!(
        sidecars.len(),
        1,
        "only materials/bg.wgsl; skip wasm-src and tjm.json"
    );
    assert_eq!(
        sidecars.get("materials/bg.wgsl").map(Vec::as_slice),
        Some(wgsl.as_slice())
    );

    let parsed = Theme::parse(&discovered.themes[1].text).expect("drop-in theme parses");
    assert_eq!(parsed.name, DROPIN_NAME);
    assert_eq!(parsed.validate(), Ok(()));
    assert_eq!(
        parsed.required_built_in_permissions(),
        RequiredBuiltInPermissions {
            desktop: RequiredDesktopOperations::default(),
            bundle: RequiredBundlePermissions {
                run_module: true,
                ..RequiredBundlePermissions::default()
            },
        }
    );
}
