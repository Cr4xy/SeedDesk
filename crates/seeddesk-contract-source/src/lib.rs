//! Conservative production-source provenance for the desktop contract.
//!
//! Only the key producer's build script (`seeddesk-desktop-contract`) and the
//! Mutator's revision inspection link this crate. The running desktop carries
//! the resulting key, never this parser.

use proc_macro2 as proc_macro_tokens;
use quote::ToTokens;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use syn::visit_mut::VisitMut;

pub const ALGORITHM: &str = "seeddesk-desktop-contract-source-v6";
const CORE: &str = "crates/seeddesk-core";
/// The package whose build script derives the key with this crate and
/// compiles it in.
const KEY_PRODUCER: &str = "crates/seeddesk-desktop-contract";
const KEY_PRODUCER_NAME: &str = "seeddesk_desktop_contract";

pub struct Identity {
    pub key: [u8; 32],
    pub inputs: Vec<String>,
}

/// A missing path is distinct from a failed read. Neither adapter executes
/// the revision it describes.
pub trait Source {
    fn read(&self, path: &str) -> Result<Option<Vec<u8>>, String>;
}

pub fn derive(source: &impl Source) -> Result<Identity, String> {
    let mut walk = Walk {
        source,
        records: BTreeMap::new(),
        visited: BTreeSet::new(),
        packages: BTreeMap::new(),
        registry: BTreeMap::new(),
        declarations: BTreeSet::new(),
    };
    walk.package("seeddesk_core", CORE)?;
    walk.module("seeddesk_core", "src/desktop_protocol.rs")?;
    // Build scripts for `seeddesk_core` (generates included protocol tables) and the key producer
    // (runs this walk) are semantic inputs too, with their own tests and docs stripped by the
    // production projection.
    walk.module("seeddesk_core", "build.rs")?;
    walk.package(KEY_PRODUCER_NAME, KEY_PRODUCER)?;
    walk.module(KEY_PRODUCER_NAME, "build.rs")?;
    let lock = text(source, "Cargo.lock")?;
    let packages = lock
        .split("[[package]]")
        .skip(1)
        .map(|record| {
            let name = value(record, "name").ok_or("lock package has no name")?;
            let version = value(record, "version").ok_or("lock package has no version")?;
            Ok((name, version, record))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let mut pending = BTreeSet::new();
    for root in walk.packages.keys() {
        let name = root.replace('_', "-");
        let (_, _, owner) = packages
            .iter()
            .find(|(n, _, _)| *n == name)
            .ok_or_else(|| format!("contract package {name} is absent from the lockfile"))?;
        for dependency in lock_dependencies(owner)? {
            let name = dependency
                .split_whitespace()
                .next()
                .ok_or("empty lock dependency")?;
            if walk
                .registry
                .get(root)
                .is_some_and(|dependencies| dependencies.contains(name))
            {
                pending.insert(dependency);
            }
        }
    }
    let mut selected = BTreeSet::new();
    while let Some(dependency) = pending.pop_first() {
        let parts = dependency.split_whitespace().collect::<Vec<_>>();
        let name = parts.first().ok_or("empty lock dependency")?;
        let candidates = packages
            .iter()
            .filter(|(n, v, _)| {
                n.as_str() == *name && parts.get(1).is_none_or(|version| *version == v.as_str())
            })
            .collect::<Vec<_>>();
        if candidates.len() != 1 {
            return Err(format!(
                "contract lock dependency {dependency} has {} candidates",
                candidates.len()
            ));
        }
        let (name, version, record) = candidates[0];
        if !selected.insert((name.clone(), version.clone())) {
            continue;
        }
        let mut canonical = String::new();
        for field in ["name", "version", "source", "checksum"] {
            if let Some(v) = value(record, field) {
                canonical.push_str(&format!("{field}={v}\n"));
            }
        }
        let dependencies = lock_dependencies(record)?;
        for child in &dependencies {
            canonical.push_str(&format!("dependency={child}\n"));
        }
        walk.records.insert(
            format!("dependency:{name}:{version}"),
            canonical.into_bytes(),
        );
        pending.extend(dependencies);
    }
    let mut hash = Sha256::new();
    hash.update(ALGORITHM.as_bytes());
    for (path, content) in &walk.records {
        hash.update((path.len() as u64).to_be_bytes());
        hash.update(path.as_bytes());
        hash.update((content.len() as u64).to_be_bytes());
        hash.update(content);
    }
    let mut inputs = walk
        .visited
        .union(&walk.declarations)
        .cloned()
        .collect::<Vec<_>>();
    inputs.push("Cargo.lock".into());
    Ok(Identity {
        key: hash.finalize().into(),
        inputs,
    })
}

struct Walk<'a, S> {
    source: &'a S,
    records: BTreeMap<String, Vec<u8>>,
    visited: BTreeSet<String>,
    packages: BTreeMap<String, String>,
    registry: BTreeMap<String, BTreeSet<String>>,
    declarations: BTreeSet<String>,
}

impl<S: Source> Walk<'_, S> {
    fn package(&mut self, name: &str, root: &str) -> Result<(), String> {
        if self.packages.contains_key(name) {
            return Ok(());
        }
        self.packages.insert(name.into(), root.into());
        let path = format!("{root}/Cargo.toml");
        let manifest = dependency_tables(&text(self.source, &path)?)?;
        self.visited.insert(path.clone());
        let has_build_script = self.source.read(&format!("{root}/build.rs"))?.is_some();
        if !matches!(root, CORE | KEY_PRODUCER)
            && (value(&manifest, "build").is_some() || has_build_script)
        {
            return Err(format!("{path}: unsupported local contract build producer"));
        }
        let mut section = String::new();
        let mut declaration = String::new();
        for line in manifest.lines() {
            let line = manifest_line(line)?;
            let line = line.trim();
            if line.starts_with('[') {
                if !declaration.is_empty() {
                    return Err(format!("{path}: incomplete manifest value before {line}"));
                }
                if line.contains("dependencies")
                    && !line.contains("dev-dependencies")
                    && !matches!(
                        line,
                        "[dependencies]" | "[build-dependencies]" | "[dev-dependencies]"
                    )
                {
                    return Err(format!("{path}: unsupported dependency table {line}"));
                }
                section = line.to_owned();
                continue;
            }
            if !matches!(
                section.as_str(),
                "[dependencies]" | "[build-dependencies]" | "[package]" | "[features]" | "[lib]"
            ) || line.is_empty()
            {
                continue;
            }
            declaration.push_str(line);
            if declaration.matches('{').count() != declaration.matches('}').count()
                || declaration.matches('[').count() != declaration.matches(']').count()
            {
                continue;
            }
            let (dependency, spec) = declaration
                .split_once('=')
                .ok_or("unsupported dependency declaration")?;
            let dependency = dependency.trim();
            let configuration = matches!(section.as_str(), "[package]" | "[features]" | "[lib]");
            if configuration {
                if matches!(root, CORE | KEY_PRODUCER)
                    && section == "[package]"
                    && dependency == "build"
                    && string(spec)?.as_str() != "build.rs"
                {
                    return Err(format!("{path}: unsupported contract build producer path"));
                }
                if dependency.ends_with(".workspace")
                    || (spec.trim().starts_with('{') && spec.contains("workspace"))
                {
                    return Err(format!(
                        "{path}: inherited package/library configuration is unsupported"
                    ));
                }
                if section == "[lib]"
                    && dependency == "path"
                    && string(spec)?.as_str() != "src/lib.rs"
                {
                    return Err(format!("{path}: unsupported library entry path"));
                }
                if section == "[lib]" && dependency == "proc-macro" && spec.trim() != "false" {
                    return Err(format!(
                        "{path}: local procedural contract owners are unsupported"
                    ));
                }
                if root == CORE && section == "[features]" {
                    if dependency == "default" {
                        let defaults = serde_json::from_str::<Vec<String>>(spec.trim())
                            .map_err(|e| e.to_string())?;
                        if !defaults.is_empty() {
                            return Err(
                                "the core contract supports only an empty production default"
                                    .into(),
                            );
                        }
                    } else if !matches!(
                        dependency,
                        "fault-injection" | "harness-clock" | "lock-contention"
                    ) {
                        return Err(format!(
                            "{path}: unsupported production core feature {dependency}"
                        ));
                    }
                }
                self.records.insert(
                    format!("{path}:{section}:{dependency}"),
                    spec.parse::<proc_macro_tokens::TokenStream>()
                        .map_err(|e| e.to_string())?
                        .to_string()
                        .into_bytes(),
                );
                declaration.clear();
                continue;
            }
            if inline_value(spec, "workspace")?.is_some() || spec.contains("workspace") {
                return Err(format!(
                    "{path}: workspace dependency inheritance is unsupported"
                ));
            }
            self.records.insert(
                format!("{path}:{section}:{dependency}"),
                spec.parse::<proc_macro_tokens::TokenStream>()
                    .map_err(|e| format!("{path}: invalid dependency tokens: {e}"))?
                    .to_string()
                    .into_bytes(),
            );
            if let Some(local) = inline_value(spec, "path")? {
                let dependency_root = join(root, &local)?;
                self.package(&dependency.replace('-', "_"), &dependency_root)?;
            } else {
                self.registry.entry(name.to_owned()).or_default().insert(
                    inline_value(spec, "package")?.unwrap_or_else(|| dependency.to_owned()),
                );
            }
            declaration.clear();
        }
        if !declaration.is_empty() {
            return Err(format!("incomplete dependencies in {path}"));
        }
        Ok(())
    }

    fn module(&mut self, package: &str, relative: &str) -> Result<(), String> {
        let root = self
            .packages
            .get(package)
            .ok_or("unknown contract package")?
            .clone();
        let path = join(&root, relative)?;
        if !self.visited.insert(path.clone()) {
            return Ok(());
        }
        let mut file =
            syn::parse_file(&text(self.source, &path)?).map_err(|e| format!("{path}: {e}"))?;
        let mut production = Production { unsupported: false };
        production.visit_file_mut(&mut file);
        if production.unsupported {
            return Err(format!("{path}: unsupported production source item"));
        }
        let tokens = file.to_token_stream();
        self.records
            .insert(path.clone(), tokens.to_string().into_bytes());
        let directory = Path::new(&path).parent().ok_or("source has no parent")?;
        let module_directory = if relative.ends_with("/mod.rs")
            || relative == "src/lib.rs"
            || relative == "build.rs"
        {
            directory.to_path_buf()
        } else {
            directory.join(
                Path::new(relative)
                    .file_stem()
                    .ok_or("source has no stem")?,
            )
        };
        if package != "seeddesk_core" && relative == "src/lib.rs" {
            // Shared packages include inline root items conservatively, but walk submodules only
            // when actually referenced, reexported, or `#[macro_use]`-d rather than fingerprinting
            // every UI domain.
            let mut referenced = BTreeSet::new();
            roots(file.to_token_stream(), &mut referenced);
            let modules = file
                .items
                .iter()
                .filter(|item| match item {
                    syn::Item::Mod(module) => {
                        referenced.contains(&module.ident.to_string())
                            || module
                                .attrs
                                .iter()
                                .any(|attr| attr.path().is_ident("macro_use"))
                    }
                    _ => false,
                })
                .cloned()
                .collect::<Vec<_>>();
            self.modules(package, &modules, directory, &module_directory)?;
        } else {
            self.modules(package, &file.items, directory, &module_directory)?;
        }
        let mut names = BTreeSet::new();
        roots(tokens, &mut names);
        for name in names {
            if name == "crate" {
                // All core crate-qualified owners are discovered below from
                // the root declaration table, not from a maintained path list.
                let lib_path = format!("{root}/src/lib.rs");
                let mut lib =
                    syn::parse_file(&text(self.source, &lib_path)?).map_err(|e| e.to_string())?;
                let mut production = Production { unsupported: false };
                production.visit_file_mut(&mut lib);
                if production.unsupported {
                    return Err(format!("{lib_path}: unsupported crate declarations"));
                }
                let mut referenced = BTreeSet::new();
                crate_modules(file.to_token_stream(), &mut referenced);
                let mut root_references = BTreeSet::new();
                roots(lib.to_token_stream(), &mut root_references);
                for item in &lib.items {
                    if let syn::Item::Mod(module) = item {
                        if referenced.contains(&module.ident.to_string())
                            || root_references.contains(&module.ident.to_string())
                        {
                            self.modules(
                                package,
                                std::slice::from_ref(item),
                                Path::new(&root).join("src").as_path(),
                                Path::new(&root).join("src").as_path(),
                            )?;
                            referenced.remove(&module.ident.to_string());
                        }
                    }
                }
                let mut declared = BTreeSet::new();
                for item in &lib.items {
                    declared_names(item, &mut declared);
                }
                referenced.retain(|name| !declared.contains(name));
                if !referenced.is_empty() {
                    return Err(format!("{path}: unresolved crate owners {referenced:?}"));
                }
                // Root declarations/reexports participate, even when their
                // implementations are inline rather than in a domain module.
                self.records.insert(
                    lib_path.clone(),
                    lib.to_token_stream().to_string().into_bytes(),
                );
                self.declarations.insert(lib_path);
            } else if name.starts_with("seeddesk_") && name != package {
                if !self.packages.contains_key(&name) {
                    return Err(format!("{path}: undeclared local package {name}"));
                }
                self.module(&name, "src/lib.rs")?;
                let dependency_root = self
                    .packages
                    .get(&name)
                    .ok_or("unknown dependency package")?
                    .clone();
                let lib_path = format!("{dependency_root}/src/lib.rs");
                let mut lib =
                    syn::parse_file(&text(self.source, &lib_path)?).map_err(|e| e.to_string())?;
                let mut production = Production { unsupported: false };
                production.visit_file_mut(&mut lib);
                if production.unsupported {
                    return Err(format!("{lib_path}: unsupported shared declarations"));
                }
                let mut referenced = BTreeSet::new();
                qualified_modules(file.to_token_stream(), &name, &mut referenced);
                let modules = lib
                    .items
                    .iter()
                    .filter(|item| {
                        matches!(item, syn::Item::Mod(module)
                    if referenced.contains(&module.ident.to_string()))
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                let directory = Path::new(&dependency_root).join("src");
                self.modules(&name, &modules, &directory, &directory)?;
            }
        }
        self.includes(package, &path, file.to_token_stream())?;
        // Other build scripts declare generated-source inputs via `cargo:rerun-if-changed=`;
        // `KEY_PRODUCER_NAME` is excluded because it generates no source and its rebuild set is
        // this walk's discovered inputs.
        if relative == "build.rs" && package != KEY_PRODUCER_NAME {
            let literals = literals(file.to_token_stream());
            for literal in literals {
                if let Some(input) = literal.strip_prefix("cargo:rerun-if-changed=") {
                    if input.is_empty() || input.contains(['{', '}']) {
                        return Err(format!(
                            "{path}: producer input declarations must be literal paths"
                        ));
                    }
                    let input = join(&root, input)?;
                    if input == "Cargo.lock" {
                        continue;
                    }
                    if input.ends_with(".rs") {
                        let relative = relative_to(&root, &input);
                        self.module(package, &relative)?;
                    } else {
                        self.data(&input)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn modules(
        &mut self,
        package: &str,
        items: &[syn::Item],
        directory: &Path,
        module_directory: &Path,
    ) -> Result<(), String> {
        let root = self.packages.get(package).ok_or("unknown package")?.clone();
        for item in items {
            if let syn::Item::Mod(module) = item {
                if let Some((_, children)) = &module.content {
                    self.modules(
                        package,
                        children,
                        directory,
                        &module_directory.join(module.ident.to_string()),
                    )?;
                    continue;
                }
                let explicit = module.attrs.iter().find_map(|attr| {
                    if attr.path().is_ident("path") {
                        if let syn::Meta::NameValue(meta) = &attr.meta {
                            if let syn::Expr::Lit(expr) = &meta.value {
                                if let syn::Lit::Str(s) = &expr.lit {
                                    return Some(s.value());
                                }
                            }
                        }
                    }
                    None
                });
                let choices = if let Some(explicit) = explicit {
                    vec![join(&directory.to_string_lossy(), &explicit)?]
                } else {
                    vec![
                        join(
                            &module_directory.to_string_lossy(),
                            &format!("{}.rs", module.ident),
                        )?,
                        join(
                            &module_directory.to_string_lossy(),
                            &format!("{}/mod.rs", module.ident),
                        )?,
                    ]
                };
                let mut present = Vec::new();
                for choice in choices {
                    if self.source.read(&choice)?.is_some() {
                        present.push(choice);
                    }
                }
                if present.len() != 1 {
                    return Err(format!(
                        "contract module {} has {} source candidates",
                        module.ident,
                        present.len()
                    ));
                }
                let relative = relative_to(&root, &present[0]);
                self.module(package, &relative)?;
            }
        }
        Ok(())
    }

    fn data(&mut self, path: &str) -> Result<(), String> {
        if self.visited.insert(path.into()) {
            self.records.insert(
                path.into(),
                self.source
                    .read(path)?
                    .ok_or_else(|| format!("missing contract input {path}"))?,
            );
        }
        Ok(())
    }

    fn includes(
        &mut self,
        package: &str,
        path: &str,
        tokens: proc_macro_tokens::TokenStream,
    ) -> Result<(), String> {
        let tokens = tokens.into_iter().collect::<Vec<_>>();
        for (index, token) in tokens.iter().enumerate() {
            let proc_macro_tokens::TokenTree::Ident(name) = token else {
                if let proc_macro_tokens::TokenTree::Group(group) = token {
                    self.includes(package, path, group.stream())?;
                }
                continue;
            };
            if !matches!(
                name.to_string().as_str(),
                "include" | "include_str" | "include_bytes"
            ) {
                continue;
            }
            if !matches!(tokens.get(index+1), Some(proc_macro_tokens::TokenTree::Punct(p)) if p.as_char()=='!')
            {
                continue;
            }
            let Some(proc_macro_tokens::TokenTree::Group(group)) = tokens.get(index + 2) else {
                return Err(format!("{path}: malformed include"));
            };
            if let Ok(literal) = syn::parse2::<syn::LitStr>(group.stream()) {
                let input = join(
                    &Path::new(path)
                        .parent()
                        .ok_or("include has no parent")?
                        .to_string_lossy(),
                    &literal.value(),
                )?;
                if name == "include" {
                    let root = self.packages.get(package).ok_or("unknown package")?.clone();
                    self.module(package, &relative_to(&root, &input))?;
                } else {
                    self.data(&input)?;
                }
            } else {
                let expression = group.stream().to_string();
                let supported = [
                    ("seeddesk_core", "/seeddesk_locations.rs"),
                    ("seeddesk_core", "/pam_defaults.rs"),
                    ("seeddesk_core", "/provider_replacements.rs"),
                ]
                .iter()
                .any(|(owner, file)| {
                    package == *owner
                        && format!("concat!(env!(\"OUT_DIR\"), \"{file}\")")
                            .parse::<proc_macro_tokens::TokenStream>()
                            .is_ok_and(|tokens| tokens.to_string() == expression)
                });
                if !supported {
                    return Err(format!("{path}: unsupported generated contract include"));
                }
                // Their exact producer and declared data inputs are included
                // from the owner's build script; generated bytes are not sources.
                self.module(package, "build.rs")?;
            }
        }
        Ok(())
    }
}

fn text(source: &impl Source, path: &str) -> Result<String, String> {
    String::from_utf8(
        source
            .read(path)?
            .ok_or_else(|| format!("missing contract source {path}"))?,
    )
    .map_err(|e| e.to_string())
}

fn string(value: &str) -> Result<String, String> {
    serde_json::from_str(value.trim()).map_err(|e| format!("invalid manifest/lock string: {e}"))
}

fn value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name.trim() == key).then(|| string(value).ok()).flatten()
    })
}

fn lock_dependencies(record: &str) -> Result<BTreeSet<String>, String> {
    let Some((_, rest)) = record.split_once("dependencies = [") else {
        return Ok(BTreeSet::new());
    };
    let (dependencies, _) = rest
        .split_once(']')
        .ok_or("unterminated lock dependencies")?;
    dependencies
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| string(line.trim_end_matches(',')))
        .collect()
}

fn manifest_line(line: &str) -> Result<String, String> {
    let mut quoted = false;
    let mut escaped = false;
    let mut output = String::new();
    for ch in line.chars() {
        if !quoted && ch == '#' {
            break;
        }
        if !quoted && ch == '\'' {
            return Err("single-quoted manifest values are unsupported".into());
        }
        output.push(ch);
        if escaped {
            escaped = false;
        } else if quoted && ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        }
    }
    if quoted {
        return Err("multiline manifest strings are unsupported".into());
    }
    Ok(output)
}

// Cargo's normalized registry manifests use [dependencies.name] instead of
// inline tables. Project only those named tables into the same bounded reader;
// target-specific, inherited and more deeply nested declarations still refuse.
fn dependency_tables(manifest: &str) -> Result<String, String> {
    let mut output = String::new();
    let mut table: Option<(String, String, String)> = None;
    for line in manifest.lines() {
        let line = manifest_line(line)?;
        let line = line.trim();
        if line.starts_with('[') {
            if let Some((kind, name, body)) = table.take() {
                write_dependency_table(&mut output, &kind, &name, &body)?;
            }
            let named = ["dependencies", "build-dependencies"]
                .into_iter()
                .find_map(|kind| {
                    line.strip_prefix(&format!("[{kind}."))
                        .and_then(|name| name.strip_suffix(']'))
                        .map(|name| (kind, name))
                });
            if let Some((kind, name)) = named {
                if name.is_empty()
                    || !name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                {
                    return Err(format!("unsupported named dependency table {line}"));
                }
                table = Some((kind.to_owned(), name.to_owned(), String::new()));
                continue;
            }
        }
        if let Some((_, _, body)) = table.as_mut() {
            body.push_str(line);
            body.push('\n');
        } else {
            output.push_str(line);
            output.push('\n');
        }
    }
    if let Some((kind, name, body)) = table {
        write_dependency_table(&mut output, &kind, &name, &body)?;
    }
    Ok(output)
}

fn write_dependency_table(
    output: &mut String,
    kind: &str,
    name: &str,
    body: &str,
) -> Result<(), String> {
    let mut fields = BTreeMap::new();
    let mut declaration = String::new();
    for line in body.lines().filter(|line| !line.is_empty()) {
        declaration.push_str(line);
        if declaration.matches('[').count() != declaration.matches(']').count()
            || declaration.matches('{').count() != declaration.matches('}').count()
        {
            continue;
        }
        let (key, value) = declaration
            .split_once('=')
            .ok_or("unsupported named dependency field")?;
        let key = key.trim();
        if key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || value.trim().starts_with('{')
            || fields
                .insert(key.to_owned(), value.trim().to_owned())
                .is_some()
        {
            return Err("unsupported or duplicate named dependency field".into());
        }
        declaration.clear();
    }
    if !declaration.is_empty() || fields.is_empty() {
        return Err("incomplete named dependency table".into());
    }
    output.push_str(&format!("[{kind}]\n{name} = {{"));
    for (key, value) in fields {
        output.push_str(&format!("{key} = {value},"));
    }
    output.push_str("}\n");
    Ok(())
}

fn inline_value(text: &str, key: &str) -> Result<Option<String>, String> {
    for part in text
        .trim()
        .trim_start_matches('{')
        .trim_end_matches('}')
        .split(',')
    {
        if let Some((name, value)) = part.split_once('=') {
            if name.trim() == key {
                return string(value).map(Some);
            }
        }
    }
    Ok(None)
}

fn relative_to(root: &str, path: &str) -> String {
    let root = Path::new(root).components().collect::<Vec<_>>();
    let path = Path::new(path).components().collect::<Vec<_>>();
    let common = root.iter().zip(&path).take_while(|(a, b)| a == b).count();
    let mut relative = PathBuf::new();
    for _ in common..root.len() {
        relative.push("..");
    }
    for component in &path[common..] {
        relative.push(component.as_os_str());
    }
    relative.to_string_lossy().into_owned()
}

fn join(parent: &str, child: &str) -> Result<String, String> {
    let mut result = PathBuf::new();
    for component in Path::new(parent).join(child).components() {
        match component {
            Component::Normal(segment) => result.push(segment),
            Component::CurDir => {}
            Component::ParentDir if result.pop() => {}
            _ => return Err("contract input escaped the repository".into()),
        }
    }
    result
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| "non-UTF-8 contract path".into())
}

// The token visitors below inspect macro bodies too; serialized declarations
// generated by change-set macros are therefore not invisible to the key.
fn roots(tokens: proc_macro_tokens::TokenStream, names: &mut BTreeSet<String>) {
    let tokens = tokens.into_iter().collect::<Vec<_>>();
    for (i, token) in tokens.iter().enumerate() {
        if let proc_macro_tokens::TokenTree::Group(group) = token {
            roots(group.stream(), names);
        }
        if let proc_macro_tokens::TokenTree::Ident(ident) = token {
            if matches!(tokens.get(i+1), Some(proc_macro_tokens::TokenTree::Punct(p)) if p.as_char()==':')
                && matches!(tokens.get(i+2), Some(proc_macro_tokens::TokenTree::Punct(p)) if p.as_char()==':')
            {
                names.insert(ident.to_string());
            }
        }
    }
}

fn declared_names(item: &syn::Item, names: &mut BTreeSet<String>) {
    match item {
        syn::Item::Const(item) => {
            names.insert(item.ident.to_string());
        }
        syn::Item::Enum(item) => {
            names.insert(item.ident.to_string());
        }
        syn::Item::Fn(item) => {
            names.insert(item.sig.ident.to_string());
        }
        syn::Item::Static(item) => {
            names.insert(item.ident.to_string());
        }
        syn::Item::Struct(item) => {
            names.insert(item.ident.to_string());
        }
        syn::Item::Trait(item) => {
            names.insert(item.ident.to_string());
        }
        syn::Item::Type(item) => {
            names.insert(item.ident.to_string());
        }
        syn::Item::Union(item) => {
            names.insert(item.ident.to_string());
        }
        syn::Item::Use(item) => use_names(&item.tree, names),
        _ => {}
    }
}
fn use_names(tree: &syn::UseTree, names: &mut BTreeSet<String>) {
    match tree {
        syn::UseTree::Name(name) => {
            names.insert(name.ident.to_string());
        }
        syn::UseTree::Rename(name) => {
            names.insert(name.rename.to_string());
        }
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                use_names(tree, names);
            }
        }
        syn::UseTree::Path(path) => use_names(&path.tree, names),
        syn::UseTree::Glob(_) => {}
    }
}

fn crate_modules(tokens: proc_macro_tokens::TokenStream, names: &mut BTreeSet<String>) {
    qualified_modules(tokens, "crate", names);
}

fn qualified_modules(
    tokens: proc_macro_tokens::TokenStream,
    qualifier: &str,
    names: &mut BTreeSet<String>,
) {
    let tokens = tokens.into_iter().collect::<Vec<_>>();
    for (i, token) in tokens.iter().enumerate() {
        if let proc_macro_tokens::TokenTree::Group(group) = token {
            qualified_modules(group.stream(), qualifier, names);
        }
        if matches!(token, proc_macro_tokens::TokenTree::Ident(ident) if ident==qualifier) {
            if let Some(proc_macro_tokens::TokenTree::Ident(name)) = tokens.get(i + 3) {
                names.insert(name.to_string());
            }
            if let Some(proc_macro_tokens::TokenTree::Group(group)) = tokens.get(i + 3) {
                let mut first = true;
                for part in group.stream() {
                    match part {
                        proc_macro_tokens::TokenTree::Ident(name) if first => {
                            names.insert(name.to_string());
                            first = false;
                        }
                        proc_macro_tokens::TokenTree::Punct(p) if p.as_char() == ',' => {
                            first = true
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

fn literals(tokens: proc_macro_tokens::TokenStream) -> Vec<String> {
    let mut values = Vec::new();
    for token in tokens {
        match token {
            proc_macro_tokens::TokenTree::Group(group) => values.extend(literals(group.stream())),
            proc_macro_tokens::TokenTree::Literal(literal) => {
                if let Ok(literal) = syn::parse_str::<syn::LitStr>(&literal.to_string()) {
                    values.push(literal.value());
                }
            }
            _ => {}
        }
    }
    values
}

struct Production {
    unsupported: bool,
}

fn attributes(attrs: &mut Vec<syn::Attribute>) {
    attrs.retain(|attr| !attr.path().is_ident("doc"));
}

fn production_cfg(meta: &syn::Meta) -> Option<bool> {
    match meta {
        syn::Meta::Path(path) if path.is_ident("test") => Some(false),
        syn::Meta::NameValue(value) if value.path.is_ident("feature") => {
            if let syn::Expr::Lit(expr) = &value.value {
                if let syn::Lit::Str(feature) = &expr.lit {
                    if matches!(
                        feature.value().as_str(),
                        "fault-injection" | "harness-clock" | "lock-contention"
                    ) {
                        return Some(false);
                    }
                }
            }
            None
        }
        syn::Meta::List(list) => {
            use syn::parse::Parser;
            let values = syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated
                .parse2(list.tokens.clone())
                .ok()?;
            let values = values.iter().map(production_cfg).collect::<Vec<_>>();
            if list.path.is_ident("not") && values.len() == 1 {
                return values[0].map(|v| !v);
            }
            if list.path.is_ident("all") {
                if values.contains(&Some(false)) {
                    Some(false)
                } else if values.iter().all(|v| *v == Some(true)) {
                    Some(true)
                } else {
                    None
                }
            } else if list.path.is_ident("any") {
                if values.contains(&Some(true)) {
                    Some(true)
                } else if values.iter().all(|v| *v == Some(false)) {
                    Some(false)
                } else {
                    None
                }
            } else {
                None
            }
        }
        _ => None,
    }
}

fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if attr.path().is_ident("test") || attr.path().is_ident("bench") {
            return true;
        }
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let syn::Meta::List(list) = &attr.meta else {
            return false;
        };
        syn::parse2::<syn::Meta>(list.tokens.clone())
            .ok()
            .is_some_and(|meta| production_cfg(&meta) == Some(false))
    })
}

fn item_attrs(item: &mut syn::Item) -> Option<&mut Vec<syn::Attribute>> {
    Some(match item {
        syn::Item::Const(v) => &mut v.attrs,
        syn::Item::Enum(v) => &mut v.attrs,
        syn::Item::ExternCrate(v) => &mut v.attrs,
        syn::Item::Fn(v) => &mut v.attrs,
        syn::Item::ForeignMod(v) => &mut v.attrs,
        syn::Item::Impl(v) => &mut v.attrs,
        syn::Item::Macro(v) => &mut v.attrs,
        syn::Item::Mod(v) => &mut v.attrs,
        syn::Item::Static(v) => &mut v.attrs,
        syn::Item::Struct(v) => &mut v.attrs,
        syn::Item::Trait(v) => &mut v.attrs,
        syn::Item::TraitAlias(v) => &mut v.attrs,
        syn::Item::Type(v) => &mut v.attrs,
        syn::Item::Union(v) => &mut v.attrs,
        syn::Item::Use(v) => &mut v.attrs,
        _ => return None,
    })
}

impl VisitMut for Production {
    fn visit_file_mut(&mut self, file: &mut syn::File) {
        attributes(&mut file.attrs);
        file.items
            .retain_mut(|item| item_attrs(item).is_none_or(|attrs| !test_only(attrs)));
        syn::visit_mut::visit_file_mut(self, file);
    }
    fn visit_item_mut(&mut self, item: &mut syn::Item) {
        if let Some(attrs) = item_attrs(item) {
            attributes(attrs);
        } else {
            self.unsupported = true;
        }
        syn::visit_mut::visit_item_mut(self, item);
    }
    fn visit_item_mod_mut(&mut self, module: &mut syn::ItemMod) {
        if let Some((_, items)) = &mut module.content {
            items.retain_mut(|item| item_attrs(item).is_none_or(|attrs| !test_only(attrs)));
        }
        syn::visit_mut::visit_item_mod_mut(self, module);
    }
    fn visit_trait_item_mut(&mut self, item: &mut syn::TraitItem) {
        match item {
            syn::TraitItem::Fn(v) => attributes(&mut v.attrs),
            syn::TraitItem::Type(v) => attributes(&mut v.attrs),
            syn::TraitItem::Const(v) => attributes(&mut v.attrs),
            syn::TraitItem::Macro(v) => attributes(&mut v.attrs),
            _ => self.unsupported = true,
        }
        syn::visit_mut::visit_trait_item_mut(self, item);
    }
    fn visit_field_mut(&mut self, field: &mut syn::Field) {
        attributes(&mut field.attrs);
        syn::visit_mut::visit_field_mut(self, field);
    }
    fn visit_variant_mut(&mut self, variant: &mut syn::Variant) {
        attributes(&mut variant.attrs);
        syn::visit_mut::visit_variant_mut(self, variant);
    }
    fn visit_item_impl_mut(&mut self, item: &mut syn::ItemImpl) {
        item.items.retain(|item| match item {
            syn::ImplItem::Fn(v) => !test_only(&v.attrs),
            syn::ImplItem::Const(v) => !test_only(&v.attrs),
            syn::ImplItem::Type(v) => !test_only(&v.attrs),
            syn::ImplItem::Macro(v) => !test_only(&v.attrs),
            _ => true,
        });
        for item in &mut item.items {
            match item {
                syn::ImplItem::Fn(v) => attributes(&mut v.attrs),
                syn::ImplItem::Const(v) => attributes(&mut v.attrs),
                syn::ImplItem::Type(v) => attributes(&mut v.attrs),
                syn::ImplItem::Macro(v) => attributes(&mut v.attrs),
                _ => {}
            }
        }
        syn::visit_mut::visit_item_impl_mut(self, item);
    }
}

#[cfg(test)]
mod tests;
