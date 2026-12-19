use super::*;

struct Tree(BTreeMap<String, Vec<u8>>);
impl Source for Tree {
    fn read(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.0.get(path).cloned())
    }
}

fn tree() -> Tree {
    Tree([
        (format!("{CORE}/Cargo.toml"), b"[package]\nname = \"seeddesk-core\"\n[dependencies]\nserde = \"1.0\"\n".to_vec()),
        ("Cargo.lock".into(), b"version = 4\n[[package]]\nname = \"seeddesk-core\"\nversion = \"0.1.0\"\ndependencies = [\n \"serde\",\n]\n[[package]]\nname = \"seeddesk-desktop-contract\"\nversion = \"0.1.0\"\ndependencies = [\n \"seeddesk-core\",\n]\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry+fixture\"\nchecksum = \"first\"\n".to_vec()),
        (format!("{CORE}/src/lib.rs"), b"pub mod desktop_protocol; pub mod model;".to_vec()),
        (format!("{CORE}/build.rs"), b"fn main() {}".to_vec()),
        (format!("{KEY_PRODUCER}/Cargo.toml"), b"[package]\nname = \"seeddesk-desktop-contract\"\n[dependencies]\nseeddesk-core = { path = \"../seeddesk-core\" }\n".to_vec()),
        (format!("{KEY_PRODUCER}/build.rs"), b"fn main() {}".to_vec()),
        (format!("{CORE}/src/desktop_protocol.rs"), b"use crate::model::Point; mod wire; pub const API: u32 = 64; pub const SCHEMA: u32 = 45;".to_vec()),
        (format!("{CORE}/src/desktop_protocol/wire.rs"), b"#[derive(Serialize, Deserialize)] pub struct Wire { pub pointer: crate::model::Point }".to_vec()),
        (format!("{CORE}/src/model.rs"), b"#[derive(Serialize, Deserialize)] pub struct Point { pub x: f64, pub y: f64 }".to_vec()),
    ].into_iter().collect())
}

fn replace(tree: &mut Tree, path: &str, from: &str, to: &str) {
    let bytes = tree.0.get_mut(path).unwrap();
    *bytes = String::from_utf8(bytes.clone())
        .unwrap()
        .replace(from, to)
        .into_bytes();
}

#[test]
fn unrelated_policy_comments_docs_and_test_only_code_preserve_the_key() {
    let mut source = tree();
    let original = derive(&source).unwrap().key;
    source.0.insert(
        "crates/unrelated-shelf/src/main.rs".into(),
        b"fn main() { panic!(); }".to_vec(),
    );
    let path = format!("{CORE}/src/desktop_protocol/wire.rs");
    replace(
        &mut source,
        &path,
        "pub struct",
        "/// a new comment\n// another comment\npub struct",
    );
    source
        .0
        .get_mut(&path)
        .unwrap()
        .extend_from_slice(b"\n#[cfg(test)] mod tests { include!(\"missing.rs\"); }\n#[test] fn unrelated_test() { include!(\"also-missing.rs\"); }");
    assert_eq!(derive(&source).unwrap().key, original);
}

#[test]
fn reused_numeric_epochs_do_not_hide_a_changed_contract() {
    let original = derive(&tree()).unwrap().key;
    for (path, from, to) in [
        (
            "desktop_protocol/wire.rs",
            "pub pointer:",
            "#[serde(default)] pub pointer:",
        ),
        (
            "desktop_protocol/wire.rs",
            "pub pointer:",
            "#[serde(rename = \"position\")] pub pointer:",
        ),
        ("model.rs", "pub x: f64", "pub x: u32"),
        ("desktop_protocol.rs", "64", "65"),
    ] {
        let mut source = tree();
        replace(&mut source, &format!("{CORE}/src/{path}"), from, to);
        assert_ne!(derive(&source).unwrap().key, original, "{path} {to}");
    }
}

#[test]
fn macros_codecs_bounds_and_dependency_versions_participate() {
    let mut source = tree();
    let path = format!("{CORE}/src/desktop_protocol/wire.rs");
    source.0.get_mut(&path).unwrap().extend_from_slice(
        b"\nmacro_rules! changes { ($name:ident) => { pub struct $name { value: u32 } }; } changes!(Delta); const BOUND: usize = 32; fn serialize() -> usize { BOUND }"
    );
    let original = derive(&source).unwrap().key;
    for (from, to) in [
        ("value: u32", "value: u64"),
        ("32", "33"),
        ("{ BOUND }", "{ BOUND + 1 }"),
    ] {
        let mut changed = Tree(source.0.clone());
        replace(&mut changed, &path, from, to);
        assert_ne!(derive(&changed).unwrap().key, original);
    }
    replace(&mut source, "Cargo.lock", "1.0.0", "1.0.1");
    assert_ne!(derive(&source).unwrap().key, original);
}

#[test]
fn missing_or_unresolved_owners_refuse_instead_of_omitting_inputs() {
    let mut source = tree();
    source.0.remove(&format!("{CORE}/src/model.rs"));
    assert!(derive(&source).is_err());
    let mut source = tree();
    replace(
        &mut source,
        &format!("{CORE}/src/desktop_protocol/wire.rs"),
        "crate::model",
        "crate::unresolved",
    );
    assert!(derive(&source).is_err());
}

#[test]
fn input_order_and_repository_location_do_not_name_the_contract() {
    let source = tree();
    let reversed = Tree(
        source
            .0
            .iter()
            .rev()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    );
    assert_eq!(derive(&source).unwrap().key, derive(&reversed).unwrap().key);
    assert!(derive(&source)
        .unwrap()
        .inputs
        .contains(&format!("{CORE}/src/model.rs")));
}

#[test]
fn generated_provider_table_keeps_its_declared_producer_input() {
    let mut source = tree();
    source
        .0
        .get_mut(&format!("{CORE}/src/desktop_protocol/wire.rs"))
        .unwrap()
        .extend_from_slice(
            b"\ninclude!(concat!(env!(\"OUT_DIR\"), \"/provider_replacements.rs\"));",
        );
    source.0.insert(
        format!("{CORE}/build.rs"),
        b"fn main() { println!(\"cargo:rerun-if-changed=../../config/host-requirements.json\"); }"
            .to_vec(),
    );
    source.0.insert(
        "config/host-requirements.json".into(),
        b"declared pairs".to_vec(),
    );
    let original = derive(&source).unwrap();
    assert!(original
        .inputs
        .contains(&"config/host-requirements.json".to_owned()));
    source.0.insert(
        "config/host-requirements.json".into(),
        b"changed pairs".to_vec(),
    );
    assert_ne!(derive(&source).unwrap().key, original.key);
    source.0.remove("config/host-requirements.json");
    assert!(derive(&source).is_err());
}

#[test]
fn malformed_or_dynamic_includes_fail_closed() {
    let mut source = tree();
    source
        .0
        .get_mut(&format!("{CORE}/src/desktop_protocol/wire.rs"))
        .unwrap()
        .extend_from_slice(b"\ninclude!(concat!(env!(\"UNDECLARED_GENERATOR\"), \"wire.rs\"));");
    assert!(derive(&source).is_err());
}

#[test]
fn the_key_producer_and_its_normalizer_participate_and_declare_the_walk() {
    let mut source = tree();
    source.0.insert(
        format!("{KEY_PRODUCER}/Cargo.toml"),
        b"[package]\nname = \"seeddesk-desktop-contract\"\n[dependencies]\nseeddesk-core = { path = \"../seeddesk-core\" }\n[build-dependencies]\nseeddesk-contract-source = { path = \"../seeddesk-contract-source\" }\n"
            .to_vec(),
    );
    source.0.insert(
        format!("{KEY_PRODUCER}/build.rs"),
        br#"fn main() {
            let contract = seeddesk_contract_source::derive(&Checkout).unwrap();
            for input in &contract.inputs { println!("cargo:rerun-if-changed=../../{input}"); }
        }"#
        .to_vec(),
    );
    source.0.insert(
        "crates/seeddesk-contract-source/Cargo.toml".into(),
        b"[package]\nname = \"seeddesk-contract-source\"\n[dependencies]\nhasher = \"1.0\"\n"
            .to_vec(),
    );
    source.0.insert(
        "crates/seeddesk-contract-source/src/lib.rs".into(),
        b"pub fn derive() -> u32 { 6 }".to_vec(),
    );
    replace(
        &mut source,
        "Cargo.lock",
        "dependencies = [\n \"seeddesk-core\",\n]",
        "dependencies = [\n \"seeddesk-contract-source\",\n \"seeddesk-core\",\n]",
    );
    source.0.get_mut("Cargo.lock").unwrap().extend_from_slice(
        b"[[package]]\nname = \"seeddesk-contract-source\"\nversion = \"0.1.0\"\ndependencies = [\n \"hasher\",\n]\n[[package]]\nname = \"hasher\"\nversion = \"1.0.0\"\nsource = \"registry+fixture\"\nchecksum = \"hasher-first\"\n",
    );
    let identity = derive(&source).unwrap();
    for path in [
        format!("{KEY_PRODUCER}/Cargo.toml"),
        format!("{KEY_PRODUCER}/build.rs"),
        "crates/seeddesk-contract-source/Cargo.toml".to_owned(),
        "crates/seeddesk-contract-source/src/lib.rs".to_owned(),
    ] {
        assert!(identity.inputs.contains(&path), "{path}");
    }
    for (path, from, to) in [
        (
            format!("{KEY_PRODUCER}/build.rs"),
            ".unwrap()",
            ".expect(\"key\")",
        ),
        (
            "crates/seeddesk-contract-source/src/lib.rs".to_owned(),
            "{ 6 }",
            "{ 7 }",
        ),
        ("Cargo.lock".to_owned(), "hasher-first", "hasher-second"),
    ] {
        let mut changed = Tree(source.0.clone());
        replace(&mut changed, &path, from, to);
        assert_ne!(derive(&changed).unwrap().key, identity.key, "{path}");
    }
    let mut missing = Tree(source.0.clone());
    missing.0.remove(&format!("{KEY_PRODUCER}/build.rs"));
    assert!(derive(&missing).is_err());
    replace(
        &mut source,
        &format!("{KEY_PRODUCER}/Cargo.toml"),
        "[package]",
        "[package]\nbuild = \"other.rs\"",
    );
    assert!(derive(&source).is_err());
}

#[test]
fn a_build_producer_below_the_core_other_than_its_own_refuses() {
    let mut source = tree();
    source
        .0
        .get_mut(&format!("{CORE}/Cargo.toml"))
        .unwrap()
        .extend_from_slice(b"seeddesk-text = { path = \"../seeddesk-text\" }\n");
    replace(
        &mut source,
        "Cargo.lock",
        " \"serde\",",
        " \"seeddesk-text\",\n \"serde\",",
    );
    source
        .0
        .get_mut("Cargo.lock")
        .unwrap()
        .extend_from_slice(b"[[package]]\nname = \"seeddesk-text\"\nversion = \"0.1.0\"\n");
    source.0.insert(
        "crates/seeddesk-text/Cargo.toml".into(),
        b"[package]\nname = \"seeddesk-text\"\n".to_vec(),
    );
    source.0.insert(
        "crates/seeddesk-text/src/lib.rs".into(),
        b"pub struct Font;".to_vec(),
    );
    let identity = derive(&source).unwrap();
    assert!(identity
        .inputs
        .contains(&"crates/seeddesk-text/Cargo.toml".to_owned()));
    // A font transform, or any other generator, below the core would make
    // its generated bytes contract inputs nothing here declares.
    source.0.insert(
        "crates/seeddesk-text/build.rs".into(),
        b"fn main() { println!(\"cargo:rerun-if-changed=font.ttf\"); }".to_vec(),
    );
    assert!(derive(&source).is_err());
    source.0.remove("crates/seeddesk-text/build.rs");
    replace(
        &mut source,
        "crates/seeddesk-text/Cargo.toml",
        "[package]",
        "[package]\nbuild = \"build.rs\"",
    );
    assert!(derive(&source).is_err());
}

#[test]
fn unrelated_locked_versions_and_dependency_formatting_preserve_identity() {
    let mut source = tree();
    let path = format!("{CORE}/Cargo.toml");
    replace(
        &mut source,
        &path,
        "serde = \"1.0\"",
        "serde = { version = \"1.0\", features = [\"derive\"] }",
    );
    let original = derive(&source).unwrap().key;
    replace(&mut source, &path, "version =", "version    =");
    assert_eq!(derive(&source).unwrap().key, original);
    replace(&mut source, "Cargo.lock", "\"serde\",", "\"serde 1.0.0\",");
    // Selecting the same version with an explicit disambiguator is unchanged.
    source.0.get_mut("Cargo.lock").unwrap().extend_from_slice(b"\n[[package]]\nname = \"serde\"\nversion = \"2.0.0\"\nsource = \"registry+unrelated\"\nchecksum = \"other\"\n");
    assert_eq!(derive(&source).unwrap().key, original);
}

#[test]
fn named_dependency_tables_keep_features_aliases_paths_and_locked_provenance() {
    let mut source = tree();
    let path = format!("{CORE}/Cargo.toml");
    source.0.insert(
        path.clone(),
        br#"
[package]
name = "seeddesk-core"
[dependencies.serde_alias]
package = "serde"
version = "1.0"
features = [
    "derive",
    "rc",
]
default-features = false
[dependencies.fixture]
path = "../fixture"
[build-dependencies.serde_alias]
package = "serde"
version = "1.0"
"#
        .to_vec(),
    );
    source.0.insert(
        "crates/fixture/Cargo.toml".into(),
        b"[package]\nname = \"fixture\"\n".to_vec(),
    );
    source
        .0
        .get_mut("Cargo.lock")
        .unwrap()
        .extend_from_slice(b"\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n");
    let original = derive(&source).unwrap();
    assert!(original
        .inputs
        .contains(&"crates/fixture/Cargo.toml".to_owned()));
    for (file, from, to) in [
        (
            path.as_str(),
            "default-features = false",
            "default-features = true",
        ),
        (path.as_str(), "\"derive\"", "\"alloc\""),
        (
            "Cargo.lock",
            "checksum = \"first\"",
            "checksum = \"second\"",
        ),
    ] {
        let mut changed = Tree(source.0.clone());
        replace(&mut changed, file, from, to);
        assert_ne!(derive(&changed).unwrap().key, original.key, "{from}");
    }
    replace(
        &mut source,
        &path,
        "[dependencies.fixture]",
        "[target.cfg.dependencies.fixture]",
    );
    assert!(
        derive(&source).is_err(),
        "target selection remains unsupported"
    );
}

#[test]
fn shared_root_reexports_keep_their_type_owner_in_the_contract() {
    let mut source = tree();
    replace(
        &mut source,
        &format!("{CORE}/src/lib.rs"),
        "pub mod model;",
        "pub mod model; pub use model::Point;",
    );
    replace(
        &mut source,
        &format!("{CORE}/src/desktop_protocol.rs"),
        "crate::model::Point",
        "crate::Point",
    );
    replace(
        &mut source,
        &format!("{CORE}/src/desktop_protocol/wire.rs"),
        "crate::model::Point",
        "crate::Point",
    );
    let original = derive(&source).unwrap().key;
    replace(
        &mut source,
        &format!("{CORE}/src/model.rs"),
        "pub x: f64",
        "pub x: u32",
    );
    assert_ne!(derive(&source).unwrap().key, original);
}

#[test]
fn independent_shared_modules_are_excluded_but_qualified_owners_are_kept() {
    let mut source = tree();
    source
        .0
        .get_mut(&format!("{CORE}/Cargo.toml"))
        .unwrap()
        .extend_from_slice(b"seeddesk-fixture = { path = \"../seeddesk-fixture\" }\n");
    replace(
        &mut source,
        "Cargo.lock",
        " \"serde\",",
        " \"serde\",\n \"seeddesk-fixture\",",
    );
    source
        .0
        .get_mut("Cargo.lock")
        .unwrap()
        .extend_from_slice(b"\n[[package]]\nname = \"seeddesk-fixture\"\nversion = \"0.1.0\"\n");
    source.0.insert(
        "crates/seeddesk-fixture/Cargo.toml".into(),
        b"[package]\nname = \"seeddesk-fixture\"\n".to_vec(),
    );
    source.0.insert(
        "crates/seeddesk-fixture/src/lib.rs".into(),
        b"pub mod wire; pub mod editor;".to_vec(),
    );
    source.0.insert(
        "crates/seeddesk-fixture/src/wire.rs".into(),
        b"pub struct Widget {pub value: u32}".to_vec(),
    );
    source.0.insert(
        "crates/seeddesk-fixture/src/editor.rs".into(),
        b"pub fn edit() {}".to_vec(),
    );
    replace(
        &mut source,
        &format!("{CORE}/src/desktop_protocol/wire.rs"),
        "crate::model::Point",
        "seeddesk_fixture::wire::Widget",
    );
    source
        .0
        .get_mut("crates/seeddesk-fixture/Cargo.toml")
        .unwrap()
        .extend_from_slice(b"\n[features]\ndefault = []\nwide = []\n");
    source.0.insert("crates/seeddesk-fixture/src/wire.rs".into(),
        b"#[cfg(feature = \"wide\")] pub struct Widget {pub value: u64} #[cfg(not(feature = \"wide\"))] pub struct Widget {pub value: u32}".to_vec());
    let original = derive(&source).unwrap().key;
    let mut changed_default = Tree(source.0.clone());
    replace(
        &mut changed_default,
        "crates/seeddesk-fixture/Cargo.toml",
        "default = []",
        "default = [\"wide\"]",
    );
    assert_ne!(
        derive(&changed_default).unwrap().key,
        original,
        "unchanged cfg-selected wire alternatives still need default provenance"
    );

    replace(
        &mut source,
        "crates/seeddesk-fixture/src/editor.rs",
        "{}",
        "{ panic!(); }",
    );
    assert_eq!(derive(&source).unwrap().key, original);
    replace(
        &mut source,
        "crates/seeddesk-fixture/src/wire.rs",
        "u32",
        "u64",
    );
    assert_ne!(derive(&source).unwrap().key, original);
    // A reached implementation can use a command reexported by its own root,
    // as the text editor uses the shared field-command vocabulary.
    source.0.insert(
        "crates/seeddesk-fixture/src/lib.rs".into(),
        b"pub mod wire; pub mod editor; pub use wire::Widget; pub use editor::edit;".to_vec(),
    );
    source.0.insert(
        "crates/seeddesk-fixture/src/editor.rs".into(),
        b"pub fn edit(value: crate::Widget) {}".to_vec(),
    );
    let explicit_root = derive(&source).unwrap();
    assert!(explicit_root
        .inputs
        .contains(&"crates/seeddesk-fixture/src/editor.rs".to_owned()));
    source.0.insert(
        "crates/seeddesk-fixture/build.rs".into(),
        b"fn main() {}".to_vec(),
    );
    assert!(derive(&source).is_err());
}

#[test]
fn feature_selection_and_library_configuration_are_contract_inputs() {
    let mut source = tree();
    let manifest = format!("{CORE}/Cargo.toml");
    source.0.get_mut(&manifest).unwrap().extend_from_slice(
        b"\n[features]\ndefault = []\nharness-clock = []\n[lib]\npath = \"src/lib.rs\"\n",
    );
    let original = derive(&source).unwrap().key;
    let mut changed = Tree(source.0.clone());
    replace(
        &mut changed,
        &manifest,
        "default = []",
        "default = [\"harness-clock\"]",
    );
    assert!(
        derive(&changed).is_err(),
        "an enabled test feature is no production configuration"
    );
    let mut changed = Tree(source.0.clone());
    replace(
        &mut changed,
        &manifest,
        "path = \"src/lib.rs\"",
        "path = \"alternative.rs\"",
    );
    assert!(
        derive(&changed).is_err(),
        "never hash the wrong library entry"
    );
    replace(
        &mut source,
        &manifest,
        "[lib]",
        "[lib]\nname = \"another_library\"",
    );
    assert_ne!(derive(&source).unwrap().key, original);
}

#[test]
fn computed_rebuild_output_is_distinct_from_literal_producer_inputs() {
    let mut source = tree();
    source.0.insert(
        format!("{CORE}/build.rs"),
        br#"fn main() {
        for input in ["observed"] { println!("cargo:{}=../../{input}", "rerun-if-changed"); }
        println!("cargo:rerun-if-changed=generator-input.txt");
    }"#
        .to_vec(),
    );
    let input = format!("{CORE}/generator-input.txt");
    source.0.insert(input.clone(), b"first".to_vec());
    let identity = derive(&source).unwrap();
    assert!(identity.inputs.contains(&input));
    source.0.insert(input, b"second".to_vec());
    assert_ne!(derive(&source).unwrap().key, identity.key);
    replace(
        &mut source,
        &format!("{CORE}/build.rs"),
        "cargo:{}=../../{input}",
        "cargo:rerun-if-changed=../../{input}",
    );
    assert!(
        derive(&source).is_err(),
        "computed declarations are unsupported, never silently omitted"
    );
}
