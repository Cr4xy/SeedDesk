//! Expands `standard_jobs` via root `app_job_template`; must stay in sync with `_expand_standard`
//! in `scripts/test_job_model.py` (fixture: `scripts/app_job_template_fixture.json`).
//! Unlike the gate validator's detailed errors, this reader only rejects malformed declarations.

use std::collections::BTreeSet;

use anyhow::{bail, Context, Result};
use serde_json::{Map, Value};

const TEMPLATE_FIELD: &str = "app_job_template";
const STANDARD_FIELD: &str = "standard_jobs";
const JOB_FIELDS: [&str; 11] = [
    "id",
    "kind",
    "command",
    "description",
    "depends_on",
    "skip_hashing",
    "built_when_needed",
    "checks_inputs_of",
    "memory_mib",
    "estimated_ram_mib",
    "estimated_disk_mib",
];
/// A group name holding this stands for one group for every shared crate the
/// app uses, and those the root does not define are skipped.
const GROUP_PLACEHOLDER: &str = "{uses}";

/// `app`, the definitions declared in `path`, with the jobs and group
/// memberships its `standard_jobs` stand for put in front of its own, as the
/// gate merges them. A document without `standard_jobs` is answered as it is.
pub fn expanded(root: &Value, path: &str, mut app: Value) -> Result<Value> {
    let Some(declaration) = app.get(STANDARD_FIELD).cloned() else {
        return Ok(app);
    };
    if declaration.get("kind").and_then(Value::as_str) == Some("theme") {
        return expanded_theme(root, path, app);
    }
    let template = root
        .get(TEMPLATE_FIELD)
        .and_then(Value::as_array)
        .with_context(|| {
            format!("{path} declares {STANDARD_FIELD}, but the root definitions have no {TEMPLATE_FIELD}")
        })?;
    let defined: BTreeSet<&str> = root
        .get("groups")
        .and_then(Value::as_object)
        .map(|groups| groups.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let (directory, _) = path
        .rsplit_once('/')
        .with_context(|| format!("{path} lies in no app directory"))?;
    let (_, id) = directory.rsplit_once('/').unwrap_or(("", directory));
    let (jobs, groups) = expand(template, &defined, id, directory, &declaration)
        .with_context(|| format!("expand the {STANDARD_FIELD} {path} declares"))?;

    let object = app
        .as_object_mut()
        .with_context(|| format!("{path} must be a JSON object"))?;
    object.remove(STANDARD_FIELD);
    let own = match object.remove("jobs") {
        None => Vec::new(),
        Some(Value::Array(own)) => own,
        Some(_) => bail!("{path}: 'jobs' must be a list"),
    };
    object.insert(
        "jobs".to_owned(),
        Value::Array(jobs.into_iter().chain(own).collect()),
    );
    let mut merged = match object.remove("groups") {
        None => Map::new(),
        Some(Value::Object(groups)) => groups,
        Some(_) => bail!("{path}: 'groups' must map group names to jobs"),
    };
    for (name, members) in groups {
        let declared = match merged.get(&name) {
            None => Vec::new(),
            Some(Value::Array(declared)) => declared.clone(),
            // The gate refuses such a membership; it is left for that.
            Some(_) => continue,
        };
        let mut all: Vec<Value> = members.into_iter().map(Value::String).collect();
        for member in declared {
            if !all.contains(&member) {
                all.push(member);
            }
        }
        merged.insert(name, Value::Array(all));
    }
    object.insert("groups".to_owned(), Value::Object(merged));
    Ok(app)
}

/// A theme package's one job, the template's check: its command is
/// SeedDesk's own checker, and the package declares no `jobs` or `groups` of
/// its own, so a theme-only repository runs no command it wrote.
fn expanded_theme(root: &Value, path: &str, app: Value) -> Result<Value> {
    use sha2::{Digest, Sha256};
    for field in ["jobs", "groups"] {
        anyhow::ensure!(
            app.get(field).is_none(),
            "{path}: a theme package declares no '{field}' of its own"
        );
    }
    let declaration = &app[STANDARD_FIELD];
    anyhow::ensure!(
        declaration
            .as_object()
            .is_some_and(|object| object.len() == 1),
        "theme standard_jobs may declare only kind"
    );
    let (repository, _) = seeddesk_core::repository_apps::repository_of(path)
        .context("theme package must lie in a named repository")?;
    let directory = path
        .rsplit_once('/')
        .context("theme job has no directory")?
        .0;
    let id = directory
        .rsplit_once('/')
        .context("theme job has no identifier")?
        .1;
    let repository_key = seeddesk_core::digest::hex(Sha256::digest(repository.as_bytes()));
    let digest =
        seeddesk_core::digest::hex(Sha256::digest(format!("{repository}\0{id}").as_bytes()));
    let slug = id
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let asset_key = format!("{slug}-{}", &digest[..16]);
    let format = |value: &str| {
        value
            .replace("{asset_key}", &asset_key)
            .replace("{asset}", id)
            .replace("{directory}", directory)
            .replace("{repository_key}", &repository_key[..16])
    };
    let template = root["asset_job_template"]
        .as_array()
        .context("root has no asset job template")?;
    let mut jobs = Vec::new();
    for entry in template {
        let mut job = entry
            .as_object()
            .context("asset template needs objects")?
            .clone();
        job.remove("groups");
        job.remove("input_jobs");
        for value in job.values_mut() {
            match value {
                Value::String(text) => *text = format(text),
                Value::Array(items) => {
                    for item in items {
                        if let Value::String(text) = item {
                            *text = format(text);
                        }
                    }
                }
                _ => (),
            }
        }
        jobs.push(Value::Object(job));
    }
    Ok(serde_json::json!({"jobs": jobs}))
}

/// One formatted package or test target a template entry is made for.
struct Instance<'a> {
    suffix: &'a str,
    package: &'a str,
    target: &'a str,
}

type Groups = Vec<(String, Vec<String>)>;

fn expand(
    template: &[Value],
    defined: &BTreeSet<&str>,
    app: &str,
    directory: &str,
    declaration: &Value,
) -> Result<(Vec<Value>, Groups)> {
    let host_needs = match declaration.get("host_needs") {
        None => Vec::new(),
        Some(needs) => strings(needs).context("'host_needs' must list checked-build host needs")?,
    };
    let unique: BTreeSet<_> = host_needs.iter().collect();
    if unique.len() != host_needs.len()
        || host_needs.iter().any(|need| {
            need.split('-').any(|part| {
                part.is_empty()
                    || !part
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            })
        })
    {
        bail!("'host_needs' must list checked-build host needs, each once");
    }
    let test_host_needs = match declaration.get("test_host_needs") {
        None => Vec::new(),
        Some(needs) => {
            strings(needs).context("'test_host_needs' must list test runtime host needs")?
        }
    };
    let unique: BTreeSet<_> = test_host_needs.iter().collect();
    if unique.len() != test_host_needs.len()
        || test_host_needs.iter().any(|need| {
            need.split('-').any(|part| {
                part.is_empty()
                    || !part
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            })
        })
    {
        bail!("'test_host_needs' must list test runtime host needs, each once");
    }
    let uses = match declaration.get("uses") {
        None => Vec::new(),
        Some(uses) => strings(uses).context("'uses' must list Cargo packages")?,
    };
    let formatted: Vec<(String, String)> = entries(declaration.get("formatted"))
        .context("'formatted' must list each formatted package under its job-id suffix")?
        .iter()
        .map(|entry| Ok((field(entry, "suffix")?, field(entry, "package")?)))
        .collect::<Result<_>>()?;
    let unit = strings(declaration.get("unit").context("'unit' is missing")?)
        .context("'unit' must list cargo test invocations")?;
    let tests: Vec<(String, String, String)> = entries(declaration.get("tests"))
        .context("'tests' must list each test target under its job-id suffix")?
        .iter()
        .map(|entry| {
            Ok((
                field(entry, "suffix")?,
                field(entry, "package")?,
                field(entry, "target")?,
            ))
        })
        .collect::<Result<_>>()?;
    // The app's own test build compiles every invocation but those that test
    // a shared crate it uses alone, which that crate's own build compiles once
    // for every distinct graph the apps build it in.
    let built: Vec<&String> = unit
        .iter()
        .filter(|invocation| !tests_a_shared_crate_alone(invocation, &uses))
        .collect();
    if built.is_empty() {
        bail!("'unit' holds no invocation the app's own test build compiles");
    }
    let unit_arguments: String = built
        .iter()
        .map(|invocation| format!(" --invocation='{invocation}'"))
        .collect();
    let unit_commands = built
        .iter()
        .map(|invocation| format!("cargo test {invocation}"))
        .collect::<Vec<_>>()
        .join("; ");

    let mut jobs = Vec::new();
    let mut groups: Groups = Vec::new();
    for (position, entry) in template.iter().enumerate() {
        let entry = entry
            .as_object()
            .with_context(|| format!("template entry {} must be an object", position + 1))?;
        let instances: Vec<Instance> =
            match entry.get("each").and_then(Value::as_str).unwrap_or("app") {
                "formatted" => formatted
                    .iter()
                    .map(|(suffix, package)| Instance {
                        suffix,
                        package,
                        target: "",
                    })
                    .collect(),
                "tests" => tests
                    .iter()
                    .map(|(suffix, package, target)| Instance {
                        suffix,
                        package,
                        target,
                    })
                    .collect(),
                "app" => vec![Instance {
                    suffix: "",
                    package: "",
                    target: "",
                }],
                other => bail!("template entry {} is made for {other:?}", position + 1),
            };
        let mut names = match entry.get("groups") {
            None => Vec::new(),
            Some(names) => strings(names)
                .with_context(|| format!("template entry {}'s groups", position + 1))?,
        };
        let builtin_names = match entry.get("builtin_groups") {
            None => Vec::new(),
            Some(names) => strings(names)
                .with_context(|| format!("template entry {}'s builtin_groups", position + 1))?,
        };
        if directory.starts_with("apps/") {
            names.extend(builtin_names);
        }
        for instance in instances {
            let values = [
                ("app", app),
                ("directory", directory),
                ("unit_arguments", unit_arguments.as_str()),
                ("unit_commands", unit_commands.as_str()),
                ("suffix", instance.suffix),
                ("package", instance.package),
                ("target", instance.target),
            ];
            let fill = |text: &str| {
                values.iter().fold(text.to_owned(), |text, (name, value)| {
                    text.replace(&format!("{{{name}}}"), value)
                })
            };
            let mut job = Map::new();
            for (key, value) in entry {
                if !JOB_FIELDS.contains(&key.as_str()) {
                    continue;
                }
                let value = match value {
                    Value::String(text) => Value::String(fill(text)),
                    Value::Array(items) => Value::Array(
                        items
                            .iter()
                            .map(|item| match item {
                                Value::String(text) => Value::String(fill(text)),
                                other => other.clone(),
                            })
                            .collect(),
                    ),
                    other => other.clone(),
                };
                job.insert(key.clone(), value);
            }
            let id = job
                .get("id")
                .and_then(Value::as_str)
                .with_context(|| format!("template entry {} has no id", position + 1))?
                .to_owned();
            // Match every native compilation path, not test execution or
            // formatting. Runtime test requirements are declared separately.
            if [
                "build-rust-app",
                "build-app",
                "check-production-app",
                "clippy-app",
            ]
            .iter()
            .any(|family| id == format!("{family}-{app}"))
                && !host_needs.is_empty()
            {
                job.insert("host_needs".to_owned(), serde_json::json!(host_needs));
            }
            if entry.get("each").and_then(Value::as_str) == Some("tests")
                && !test_host_needs.is_empty()
            {
                job.insert("host_needs".to_owned(), serde_json::json!(test_host_needs));
            }
            jobs.push(Value::Object(job));
            for name in &names {
                let optional = name.contains(GROUP_PLACEHOLDER);
                let instances: Vec<String> = if optional {
                    uses.iter()
                        .map(|crate_| name.replace(GROUP_PLACEHOLDER, crate_))
                        .collect()
                } else {
                    vec![fill(name)]
                };
                for group in instances {
                    if optional && !defined.contains(group.as_str()) {
                        continue;
                    }
                    let index = match groups.iter().position(|(known, _)| *known == group) {
                        Some(index) => index,
                        None => {
                            groups.push((group, Vec::new()));
                            groups.len() - 1
                        }
                    };
                    if !groups[index].1.contains(&id) {
                        groups[index].1.push(id.clone());
                    }
                }
            }
        }
    }
    Ok((jobs, groups))
}

fn tests_a_shared_crate_alone(invocation: &str, uses: &[String]) -> bool {
    let words: Vec<&str> = invocation.split_whitespace().collect();
    matches!(words.as_slice(), ["-p", crate_] if uses.iter().any(|used| used == crate_))
}

fn strings(value: &Value) -> Result<Vec<String>> {
    value
        .as_array()
        .context("a list")?
        .iter()
        .map(|item| item.as_str().map(str::to_owned).context("a string"))
        .collect()
}

fn entries(value: Option<&Value>) -> Result<&Vec<Value>> {
    value.and_then(Value::as_array).context("a list")
}

fn field(entry: &Value, name: &str) -> Result<String> {
    entry
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .with_context(|| format!("an entry's '{name}'"))
}

#[cfg(test)]
mod tests;
