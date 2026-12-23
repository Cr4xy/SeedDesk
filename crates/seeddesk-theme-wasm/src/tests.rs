//! The compiler, run with the pinned Rust release on the showcase fixture and on
//! sources written here, and the build script's search for themes.

use std::fs;
use std::path::{Path, PathBuf};

use seeddesk_theme_sdk::mock::MockHost;
use seeddesk_theme_sdk::{WindowLatticeMode, WindowLatticeRequest, WorldEvent};
use sha2::{Digest, Sha256};

use super::discovery::{compile_shipped, Sources};
use super::*;

/// The fixture, compiled for this computer.
#[path = "../showcase/lib.rs"]
#[allow(
    unused_attributes,
    reason = "it is a crate root when compiled as a module"
)]
mod showcase;
use showcase::world;

macro_rules! compiler_test {
    ($label:literal) => {
        seeddesk_test_seal::seal_test!(rust_toolchain);
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            $label,
            std::time::Duration::from_secs(120),
        );
    };
}

fn crates() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn compiler() -> ThemeWasmCompiler {
    let toolchain = seeddesk_test_seal::rust_toolchain();
    ThemeWasmCompiler::new(toolchain.directory.join("bin/rustc"))
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(path, text).unwrap();
}

/// Copies every Rust source below `from`.
fn copy(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let (path, to) = (entry.path(), to.join(entry.file_name()));
        if path.is_dir() {
            copy(&path, &to);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            write(&to, &fs::read_to_string(path).unwrap());
        }
    }
}

/// What `folder` holds, hidden files too.
fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Compiles `source` as a whole module.
fn compile_text(folder: &Path, source: &str) -> Result<CompiledThemeWasm> {
    let lib = folder.join("wasm-src/lib.rs");
    write(&lib, source);
    let [sdk, kit] = ["seeddesk-theme-sdk", "seeddesk-theme-kit"].map(|name| crates().join(name));
    compiler().compile(&lib, &sdk, &kit, &folder.join("out/theme.wasm"))
}

const LEAST_WORLD: &str = "#![no_std]
fn step() {}
fn render(_: u32) {}
seeddesk_theme_sdk::export_world!(step: step, render: render);
seeddesk_theme_sdk::trap_on_panic!();
";

#[test]
fn the_same_source_gives_the_same_bytes_wherever_it_lies() {
    compiler_test!("compiling a module in two places");
    let temporary = tempfile::tempdir().unwrap();
    let compiled = ["here", "somewhere/much further/away"].map(|place| {
        let place = temporary.path().join(place);
        for name in ["seeddesk-theme-sdk", "seeddesk-theme-kit"] {
            copy(
                &crates().join(name).join("src"),
                &place.join(name).join("src"),
            );
        }
        let fixture = "seeddesk-theme-wasm/showcase";
        copy(&crates().join(fixture), &place.join("theme/wasm-src"));
        let out = place.join("built/theme.wasm");
        let module = compiler()
            .compile(
                &place.join("theme/wasm-src/lib.rs"),
                &place.join("seeddesk-theme-sdk"),
                &place.join("seeddesk-theme-kit"),
                &out,
            )
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(fs::read(&out).unwrap(), module.bytes);
        assert_eq!(names(out.parent().unwrap()), ["theme.wasm"]);
        module
    });
    let [module, again] = &compiled;
    assert_eq!(module.sha256, again.sha256);
    assert!(module.bytes == again.bytes);
    assert_eq!(module.sha256, digest(&module.bytes));
    assert_eq!(module.warnings, [""; 0]);

    // Nothing in it tells where it was compiled.
    let told = String::from_utf8_lossy(&module.bytes);
    for place in [temporary.path().to_str().unwrap(), ".rustup", "/src/"] {
        assert!(!told.contains(place), "{place}");
    }

    // It asks nothing of any host but the sandbox, and offers it a world.
    let ModuleInterface {
        imports,
        exports,
        memory_pages,
    } = &module.interface;
    // Two pages of stack, and one that holds all its data.
    assert_eq!(*memory_pages, 3);
    assert!(!imports.is_empty());
    for (from, name) in imports {
        assert_eq!(from, HOST_MODULE, "{name}");
        assert!(
            seeddesk_theme_sdk::ffi::IMPORTS
                .iter()
                .any(|import| import.name == name),
            "{name}"
        );
    }
    let mut exports = exports.clone();
    exports.sort();
    assert_eq!(
        exports,
        [
            "eval_window_lattice",
            "memory",
            "world_render_output",
            "world_step"
        ]
    );
    println!(
        "showcase module: {} bytes, {memory_pages} pages",
        module.bytes.len()
    );
}

#[test]
fn what_cannot_be_a_theme_s_module_is_refused_with_the_reason() {
    compiler_test!("refusing sources");
    let temporary = tempfile::tempdir().unwrap();
    let folder = temporary.path();
    let least = compile_text(folder, LEAST_WORLD).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(least.interface.imports, []);

    let warned = compile_text(folder, &format!("{LEAST_WORLD}\nfn unused() {{}}\n")).unwrap();
    assert!(warned.warnings.concat().contains("never used"));

    let broken = compile_text(folder, "#![no_std]\nfn step( {}").unwrap_err();
    assert!(broken.to_string().contains("could not compile"), "{broken}");

    // A function nobody defines, and one asked of another host.
    let undefined = LEAST_WORLD.replace(
        "fn step() {}",
        "extern \"C\" { fn read_a_file(); }\nfn step() { unsafe { read_a_file() } }",
    );
    let refused = compile_text(folder, &undefined).unwrap_err();
    assert!(refused.to_string().contains("read_a_file"), "{refused}");
    let link = "#[link(wasm_import_module = \"env\")] extern";
    let foreign = undefined.replacen("extern", link, 1);
    let refused = compile_text(folder, &foreign).unwrap_err();
    assert!(
        refused.to_string().contains("env::read_a_file"),
        "{refused}"
    );
    // The module compiled before it still stands, and nothing lies beside it.
    let out = folder.join("out");
    assert_eq!(names(&out), ["theme.wasm"]);
    let standing = fs::read(out.join("theme.wasm")).unwrap();
    assert_eq!(standing, warned.bytes);
    fs::remove_dir_all(&out).unwrap();
    compile_text(folder, &foreign).unwrap_err();
    assert_eq!(names(&out), [""; 0]);

    // A link where the module goes is replaced, not written through.
    let elsewhere = folder.join("elsewhere");
    write(&elsewhere, "untouched");
    std::os::unix::fs::symlink(&elsewhere, out.join("theme.wasm")).unwrap();
    compile_text(folder, LEAST_WORLD).unwrap();
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "untouched");
    assert!(out.join("theme.wasm").symlink_metadata().unwrap().is_file());

    // The caller's own environment is no part of the source.
    let asks = "#![no_std]\npub const HERE: &str = env!(\"SEEDDESK_RUST_TEST_TARGET\");\n";
    assert!(compile_text(folder, asks).is_err());

    let link = folder.join("link.rs");
    std::os::unix::fs::symlink(folder.join("wasm-src/lib.rs"), &link).unwrap();
    for source in [link, folder.join("nothing.rs"), folder.to_owned()] {
        let sdk = crates().join("seeddesk-theme-sdk");
        let kit = crates().join("seeddesk-theme-kit");
        let out = folder.join("refused.wasm");
        let refused = compiler().compile(&source, &sdk, &kit, &out).unwrap_err();
        assert!(refused.to_string().contains(source.to_str().unwrap()));
        assert!(!out.exists());
    }
}

#[test]
fn modules_compiled_at_once_into_one_folder_keep_out_of_each_others_way() {
    compiler_test!("compiling side by side");
    let temporary = tempfile::tempdir().unwrap();
    let out = temporary.path().join("out");
    let lib = temporary.path().join("wasm-src/lib.rs");
    write(&lib, LEAST_WORLD);
    let [sdk, kit] = ["seeddesk-theme-sdk", "seeddesk-theme-kit"].map(|name| crates().join(name));
    let compiler = compiler();
    let digests: Vec<_> = std::thread::scope(|scope| {
        let running = ["a.wasm", "b.wasm", "b.wasm"].map(|name| {
            let (compiler, lib, sdk, kit, out) = (&compiler, &lib, &sdk, &kit, out.join(name));
            scope.spawn(move || compiler.compile(lib, sdk, kit, &out).unwrap().sha256)
        });
        running.map(|one| one.join().unwrap()).into()
    });
    assert!(digests.iter().all(|digest| *digest == digests[0]));
    assert_eq!(names(&out), ["a.wasm", "b.wasm"]);
}

const MANIFEST: &str =
    r#"{"bundle": {"wasm": {"path": "wasm/PATH.wasm", "origin": {"kind": "built_in"}}}}"#;

#[test]
fn every_theme_with_a_module_s_source_is_found_and_compiled() {
    compiler_test!("finding themes");
    let temporary = tempfile::tempdir().unwrap();
    let themes = temporary.path().join("themes");
    let out = temporary.path().join("out");
    let [sdk, kit] = ["seeddesk-theme-sdk", "seeddesk-theme-kit"].map(|name| crates().join(name));
    let sources = Sources {
        themes: &themes,
        sdk: &sdk,
        kit: &kit,
    };
    let table = || fs::read_to_string(out.join("shipped_wasm.rs")).unwrap();

    // Themes without a source: the compiler is never run.
    write(&themes.join("plain.json"), "{}");
    write(&themes.join("drawn/theme.json"), "{}");
    write(&themes.join("drawn/materials/glow.wgsl"), "");
    fs::create_dir_all(&out).unwrap();
    let missing = ThemeWasmCompiler::new("/no/such/rustc");
    let shipped = compile_shipped(&missing, &sources, &out).unwrap();
    let drawn = themes.join("drawn");
    let watched = [themes.clone(), drawn.clone(), drawn.join("theme.json")];
    assert_eq!(shipped.inputs, watched);
    assert_eq!(table(), "&[\n]\n");

    for name in ["zebra", "aurora"] {
        let theme = themes.join(name);
        write(&theme.join("theme.json"), &MANIFEST.replace("PATH", name));
        write(&theme.join("wasm-src/lib.rs"), LEAST_WORLD);
    }
    write(&themes.join("aurora/wasm-src/sky/stars.rs"), "");
    let shipped =
        compile_shipped(&compiler(), &sources, &out).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(shipped.warnings, [""; 0]);
    for input in [
        themes.join("aurora"),
        themes.join("aurora/theme.json"),
        themes.join("aurora/wasm-src"),
        themes.join("aurora/wasm-src/sky/stars.rs"),
        themes.join("aurora/wasm-src/sky"),
        themes.join("zebra/wasm-src/lib.rs"),
        sdk.join("src/lib.rs"),
        kit.join("src/math.rs"),
    ] {
        assert!(shipped.inputs.contains(&input), "{}", input.display());
    }
    let written = table();
    let entries: Vec<_> = written.lines().filter(|line| line.contains('{')).collect();
    for (entry, name) in entries.iter().zip(["aurora", "zebra"]) {
        let module = fs::read(out.join(format!("themes/{name}.wasm"))).unwrap();
        assert!(
            entry.contains(&format!("theme_name: \"{name}\"")),
            "{entry}"
        );
        assert!(entry.contains(&format!("wasm_path: \"wasm/{name}.wasm\"")));
        assert!(entry.contains(&format!("sha256: \"{}\"", digest(&module))));
    }
    assert_eq!(entries.len(), 2);

    let refused = |reason: &str| {
        let refusal = compile_shipped(&missing, &sources, &out).unwrap_err();
        assert!(refusal.to_string().contains(reason), "{refusal}");
    };
    let aurora = themes.join("aurora");
    write(&aurora.join("wasm/aurora.wasm"), "");
    refused("ships this module and its source");
    let link = |to: &str, at: PathBuf| std::os::unix::fs::symlink(to, at).unwrap();
    // A link that leads nowhere is still there, and so is one on the way.
    fs::remove_dir_all(aurora.join("wasm")).unwrap();
    link("/no/such/folder", aurora.join("wasm"));
    refused("symbolic link");
    fs::remove_file(aurora.join("wasm")).unwrap();
    fs::create_dir(aurora.join("wasm")).unwrap();
    link("nowhere.wasm", aurora.join("wasm/aurora.wasm"));
    refused("symbolic link");
    fs::remove_dir_all(aurora.join("wasm")).unwrap();

    for path in [
        "",
        ".wasm",
        "wasm/.wasm",
        "/tmp/a.wasm",
        "../a.wasm",
        "wasm/../../a.wasm",
        "./a.wasm",
        "wasm//a.wasm",
        "wasm\\\\a.wasm",
        "wasm/\\na.wasm",
        "wasm/a.wat",
        "a.wasm/",
        &format!("{}.wasm", "a".repeat(252)),
    ] {
        let manifest = MANIFEST.replace("wasm/PATH.wasm", path);
        write(&aurora.join("theme.json"), &manifest);
        refused("must name a .wasm file inside the theme");
    }
    write(&aurora.join("theme.json"), r#"{"bundle": {}}"#);
    refused("origin built_in");
    fs::rename(aurora.join("theme.json"), aurora.join("other.json")).unwrap();
    refused("no such file");
    link("other.json", aurora.join("theme.json"));
    refused("symbolic link");
    fs::remove_file(aurora.join("theme.json")).unwrap();
    write(
        &aurora.join("theme.json"),
        &MANIFEST.replace("PATH", "aurora"),
    );
    fs::remove_file(aurora.join("wasm-src/lib.rs")).unwrap();
    std::os::unix::fs::symlink("sky/stars.rs", aurora.join("wasm-src/lib.rs")).unwrap();
    refused("symbolic link");
    fs::remove_dir_all(aurora.join("wasm-src")).unwrap();
    link("../zebra/wasm-src", aurora.join("wasm-src"));
    refused("symbolic link");
}

#[test]
fn every_built_in_theme_with_a_source_ships_its_module() {
    let themes = crates().join("seeddesk-appearance/themes");
    let mut with_source: Vec<String> = fs::read_dir(themes)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().join("wasm-src/lib.rs").is_file())
        .map(|entry| entry.file_name().into_string().unwrap())
        .collect();
    with_source.sort();
    let shipped: Vec<_> = SHIPPED_THEME_WASMS
        .iter()
        .map(|module| module.theme_name)
        .collect();
    assert_eq!(shipped, with_source);
    for module in SHIPPED_THEME_WASMS {
        assert_eq!(module.sha256, digest(module.bytes), "{}", module.theme_name);
        assert_eq!(shipped_theme_wasm(module.theme_name), Some(module));
        let interface = read_interface(module.bytes).expect("a module");
        assert!(interface
            .imports
            .iter()
            .all(|(from, _)| from == HOST_MODULE));
    }
    assert_eq!(shipped_theme_wasm("no-such-theme"), None);
}

#[test]
fn an_interface_is_read_from_the_binary_or_not_at_all() {
    let mut module = b"\0asm\x01\0\0\0".to_vec();
    assert_eq!(read_interface(&module), Some(ModuleInterface::default()));
    // Imports: a memory with a limit, a global, a table and a function.
    let imports = b"\x04\x01a\x01m\x02\x01\x01\x02\x01a\x01g\x03\x7f\x00\
        \x01a\x01t\x01\x70\x00\x01\x01b\x01f\x00\x00";
    module.extend([2, imports.len() as u8]);
    module.extend(imports);
    module.extend(b"\x05\x03\x01\x00\x03\x07\x05\x01\x01x\x00\x00");
    let found = read_interface(&module).expect("a module");
    let names: Vec<_> = found
        .imports
        .iter()
        .map(|(from, name)| format!("{from}.{name}"))
        .collect();
    assert_eq!(names, ["a.m", "a.g", "a.t", "b.f"]);
    assert_eq!(found.exports, ["x"]);
    assert_eq!(found.memory_pages, 3);
    for cut in [0, 7, 9, 12, module.len() - 1] {
        assert_eq!(read_interface(&module[..cut]), None, "{cut}");
    }
}

#[test]
fn original_only_themes_dir_discovers_and_compiles_cleanly() {
    let temporary = tempfile::tempdir().unwrap();
    let themes = temporary.path().join("themes");
    let out = temporary.path().join("out");
    let original_json =
        fs::read_to_string(crates().join("seeddesk-appearance/themes/original.json")).unwrap();
    write(&themes.join("original.json"), &original_json);
    fs::create_dir_all(&out).unwrap();

    let [sdk, kit] = ["seeddesk-theme-sdk", "seeddesk-theme-kit"].map(|name| crates().join(name));
    let sources = Sources {
        themes: &themes,
        sdk: &sdk,
        kit: &kit,
    };
    // With only Original present, discovery never needs to invoke rustc and produces an empty
    // shipped-WASM table.
    let missing = ThemeWasmCompiler::new("/no/such/rustc");
    let shipped = compile_shipped(&missing, &sources, &out).unwrap();
    assert_eq!(shipped.inputs, [themes]);
    assert!(shipped.warnings.is_empty());
    assert_eq!(
        fs::read_to_string(out.join("shipped_wasm.rs")).unwrap(),
        "&[\n]\n"
    );
    assert!(!out.join("themes").exists());
}

#[test]
fn unknown_drop_in_theme_dir_is_discovered_and_compiled_without_registration() {
    compiler_test!("drop-in theme discovery and compilation");
    const DROPIN: &str = "cobalt-dropin";
    assert_eq!(shipped_theme_wasm(DROPIN), None);

    let temporary = tempfile::tempdir().unwrap();
    let themes = temporary.path().join("themes");
    let out = temporary.path().join("out");
    let original_json =
        fs::read_to_string(crates().join("seeddesk-appearance/themes/original.json")).unwrap();
    write(&themes.join("original.json"), &original_json);

    let pkg = themes.join(DROPIN);
    write(&pkg.join("theme.json"), &MANIFEST.replace("PATH", DROPIN));
    write(&pkg.join("materials/bg.wgsl"), "// drop-in material\n");
    write(
        &pkg.join("wasm-src/lib.rs"),
        r#"#![no_std]
use seeddesk_theme_sdk::{emit_sdf_box, DecorationLayer, Rect};

fn step() {}
fn render(_: u32) {
    let _ = emit_sdf_box(
        DecorationLayer::Background,
        Rect::new(4.0, 4.0, 48.0, 32.0),
        4.0,
        [0.12, 0.38, 0.86, 1.0],
    );
}
seeddesk_theme_sdk::export_world!(step: step, render: render);
seeddesk_theme_sdk::trap_on_panic!();
"#,
    );

    let [sdk, kit] = ["seeddesk-theme-sdk", "seeddesk-theme-kit"].map(|name| crates().join(name));
    let sources = Sources {
        themes: &themes,
        sdk: &sdk,
        kit: &kit,
    };
    let shipped =
        compile_shipped(&compiler(), &sources, &out).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(shipped.warnings, [""; 0]);

    let wasm_bytes = fs::read(out.join(format!("themes/{DROPIN}.wasm"))).unwrap();
    let interface = read_interface(&wasm_bytes).expect("valid compiled drop-in WASM");
    assert!(
        interface
            .imports
            .iter()
            .all(|(module, _)| module == HOST_MODULE),
        "unexpected imports: {:?}",
        interface.imports
    );
    assert!(interface.exports.iter().any(|e| e == "world_step"));
    assert!(interface.exports.iter().any(|e| e == "world_render_output"));

    let table = fs::read_to_string(out.join("shipped_wasm.rs")).unwrap();
    assert!(
        table.contains(&format!("theme_name: \"{DROPIN}\"")),
        "{table}"
    );
    assert!(
        table.contains(&format!("wasm_path: \"wasm/{DROPIN}.wasm\"")),
        "{table}"
    );
    assert!(
        table.contains(&format!("sha256: \"{}\"", digest(&wasm_bytes))),
        "{table}"
    );
}

#[test]
fn the_showcase_runs_natively_on_the_mock_host_too() {
    let mut host = MockHost::new();
    let press = WorldEvent::PointerButton {
        button: 1,
        pressed: true,
        pos: [64.0, 32.0],
        timestamp_ms: 0.0,
    };
    host.dt_ms = 16.0;
    let step = host.step(&[press], || world::world_step());
    assert_eq!(step.voices.len(), 1);
    let frame = host.render(|| world::world_render_output(1));
    assert_eq!(frame.drawn.len(), 2);
    let request = WindowLatticeRequest {
        window_id_hash: 7,
        mode: WindowLatticeMode::Open,
        progress: 0.5,
        width: 800.0,
        height: 600.0,
        cols: 9,
        rows: 5,
    };
    let bent = host
        .bend(&request, world::eval_window_lattice)
        .expect("a bent window");
    assert_eq!(bent.offsets.len(), 45);
}
