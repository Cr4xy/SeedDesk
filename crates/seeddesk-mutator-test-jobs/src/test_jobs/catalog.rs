//! Models Test Jobs' Files/Definitions pages using rules shared with `scripts/test_job_model.py`
//! and `sdscheduler/src/selection.cpp`: `tjm.json` starts named jobs, `@groups` (only on
//! `hub_files`), and transitive `depends_on` (`@group` expands to merged root+app members); unknown
//! names and non-hub `@groups` are ignored.
//! Definitions/`tjm.json` are configuration (no fixed count), and pages count requested jobs even
//! if input-hash caching later skips them.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::path::Path;

use anyhow::{bail, Context, Result};
use seeddesk_core::repository_apps::AssetRepositoryCheckout;
use serde::Deserialize;

#[cfg(test)]
mod tests;

const DEFINITIONS_FILE: &str = "TestJobDefinitions.json";
const MAPPING_FILE: &str = "tjm.json";
const GROUP_PREFIX: char = '@';
/// The largest definitions or mapping document the gate reads
/// (`MAX_DOCUMENT_BYTES` in `scripts/test_job_model.py`).
const MAX_DOCUMENT_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct CatalogJob {
    pub id: String,
    pub kind: String,
    pub description: String,
    /// The jobs it depends on, by their place in [`Catalog::jobs`].
    pub needs: Vec<usize>,
    pub needed_by: Vec<usize>,
    /// Whether it runs whenever its inputs change, even where another gate
    /// already passed the same inputs.
    pub skip_hashing: bool,
    pub groups: Vec<String>,
    /// The app definitions file that declares it; `None` for SeedDesk's own.
    pub declared_in: Option<String>,
    /// How many files name it in their own entry.
    pub named_by: usize,
    /// How many files a change to which makes it pending: through their own
    /// entry, a group a hub file names, or as a job such a job needs.
    pub started_by: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FileJobs {
    Mapped {
        /// Jobs started directly by this file (direct names or hub `@groups`), excluding
        /// `built_when_needed` builds unless a started job needs them, plus `checks_inputs_of`
        /// checks for those builds.
        named: Vec<usize>,
        /// The jobs those need and its entry does not name.
        needed: Vec<usize>,
        /// The groups its entry names, for a hub file.
        groups: Vec<String>,
        /// Names in its entry that make nothing pending: a job nothing
        /// declares, or a group named by a file that is no hub.
        ignored: Vec<String>,
        hub: bool,
        /// Whether its entry marks it a test file, whose change also asks
        /// the Flake Gate for runs.
        test: bool,
    },
    /// The definitions or a `tjm.json`: what an edit makes pending depends
    /// on what it changes.
    Configuration,
    /// No entry describes it, and why.
    Unmapped(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct CatalogFile {
    pub path: String,
    pub jobs: FileJobs,
}

impl CatalogFile {
    pub fn count(&self) -> Option<usize> {
        match &self.jobs {
            FileJobs::Mapped { named, needed, .. } => Some(named.len() + needed.len()),
            FileJobs::Configuration | FileJobs::Unmapped(_) => None,
        }
    }
}

/// Every declared job, in the order the definitions declare them (SeedDesk's
/// first, then each app's), and every tracked file in path order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    pub jobs: Vec<CatalogJob>,
    pub files: Vec<CatalogFile>,
    /// The files, by their place in `files`, most jobs first and then by
    /// path, the ones no number describes last. Ranked once, because a page
    /// lays its lines out for every frame and every pointer motion.
    ranking: Vec<usize>,
}

impl Catalog {
    pub fn ranked(&self) -> &[usize] {
        &self.ranking
    }

    pub fn retained_bytes(&self) -> usize {
        self.jobs
            .iter()
            .map(|job| {
                std::mem::size_of::<CatalogJob>()
                    + job.id.len()
                    + job.kind.len()
                    + job.description.len()
                    + (job.needs.len() + job.needed_by.len()) * 8
                    + job.groups.iter().map(String::len).sum::<usize>()
            })
            .sum::<usize>()
            + self
                .files
                .iter()
                .map(|file| {
                    std::mem::size_of::<CatalogFile>()
                        + 8
                        + file.path.len()
                        + match &file.jobs {
                            FileJobs::Mapped { named, needed, .. } => {
                                (named.len() + needed.len()) * 8
                            }
                            FileJobs::Configuration => 0,
                            FileJobs::Unmapped(reason) => reason.len(),
                        }
                })
                .sum::<usize>()
    }
}

/// Whether `path` configures Test Jobs itself (`is_configuration` in
/// `scripts/test_job_model.py`).
pub fn is_configuration(path: &str) -> bool {
    path == DEFINITIONS_FILE || is_app_definitions(path) || file_name(path) == MAPPING_FILE
}

fn is_app_definitions(path: &str) -> bool {
    matches!(
        seeddesk_core::repository_apps::application_of(path),
        Some((_, DEFINITIONS_FILE))
    )
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn directory_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

fn mapping_path(directory: &str) -> String {
    if directory.is_empty() {
        MAPPING_FILE.to_owned()
    } else {
        format!("{directory}/{MAPPING_FILE}")
    }
}

/// Read the catalog of the checkout at `root`: the files Git tracks there,
/// and the definitions and mappings as they stand on disk.
#[cfg(test)]
pub fn read_catalog(root: &Path) -> Result<Catalog> {
    read_catalog_with(root, &[])
}

/// Like `read_catalog`, composing `repositories` as `with_repositories` in
/// `scripts/test_job_model.py` does: tracked files under `app-repositories/<name>/`, app
/// definitions after SeedDesk's own, dropping overridden built-in apps and duplicate apps from
/// later repositories.
pub fn read_catalog_with(root: &Path, repositories: &[AssetRepositoryCheckout]) -> Result<Catalog> {
    let listing = git_stdout(
        root,
        &["ls-files", "-z", "--cached", "--full-name"],
        "list the files the canonical checkout tracks",
    )?;
    let mut files: Vec<String> = nul_paths(&listing).map(str::to_owned).collect();
    let mut on_disk: HashMap<String, std::path::PathBuf> = HashMap::new();
    let mut offered: BTreeSet<String> = BTreeSet::new();
    let mut repository_files = Vec::new();
    for repository in repositories {
        let listing = git_stdout(
            &repository.checkout,
            &["ls-files", "-z", "--cached", "--full-name"],
            "list the files an asset repository tracks",
        )?;
        let own: Vec<&str> = nul_paths(&listing).collect();
        let apps: BTreeSet<&str> = own
            .iter()
            .filter_map(|path| {
                path.strip_suffix(&format!(
                    "/{}",
                    seeddesk_core::repository_apps::APP_MANIFEST
                ))
            })
            .filter(|directory| !directory.contains('/') && !directory.starts_with('.'))
            .collect();
        let left_out: BTreeSet<&str> = apps
            .iter()
            .copied()
            .filter(|app| offered.contains(*app))
            .collect();
        offered.extend(apps.iter().map(|app| (*app).to_owned()));
        for path in own {
            if path
                .split_once('/')
                .is_some_and(|(top, _)| left_out.contains(top))
            {
                continue;
            }
            let named = format!(
                "{}/{}/{path}",
                seeddesk_core::repository_apps::REPOSITORIES_DIRECTORY,
                repository.name
            );
            on_disk.insert(named.clone(), repository.checkout.join(path));
            repository_files.push(named);
        }
    }
    files.retain(|path| {
        !path.starts_with(&format!(
            "{}/",
            seeddesk_core::repository_apps::APPS_DIRECTORY
        )) || !seeddesk_core::repository_apps::application_of(path)
            .is_some_and(|(app, _)| offered.contains(app))
    });
    files.extend(repository_files);
    // A conflicted path is listed once for each of its stages.
    files.sort();
    files.dedup();
    let located = |path: &str| {
        on_disk
            .get(path)
            .cloned()
            .unwrap_or_else(|| root.join(path))
    };
    let definitions = read_document(&root.join(DEFINITIONS_FILE))?;
    let mut app_files: Vec<&String> = files
        .iter()
        .filter(|path| is_app_definitions(path))
        .collect();
    app_files.sort_by_key(|path| {
        (
            seeddesk_core::repository_apps::repository_of(path).is_some(),
            path.as_str(),
        )
    });
    let apps = app_files
        .into_iter()
        .map(|path| Ok((path.clone(), read_document(&located(path))?)))
        .collect::<Result<Vec<_>>>()?;
    let mappings = files
        .iter()
        .filter(|path| file_name(path) == MAPPING_FILE)
        .map(|path| {
            (
                path.clone(),
                read_document(&located(path)).map_err(|error| format!("{error:#}")),
            )
        })
        .collect();
    resolve(&definitions, &apps, &files, &mappings)
}

fn read_document(path: &Path) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path).with_context(|| format!("read {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(MAX_DOCUMENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {}", path.display()))?;
    if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
        bail!(
            "{} is larger than {MAX_DOCUMENT_BYTES} bytes",
            path.display()
        );
    }
    Ok(bytes)
}

#[derive(Deserialize)]
struct RawJob {
    id: String,
    kind: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    skip_hashing: bool,
    /// A build that runs only where a pending job needs its outputs
    /// (`built_when_needed` in `scripts/test_job_model.py`).
    #[serde(default)]
    built_when_needed: bool,
    /// The build whose input files this job checks, which reach it as they
    /// reach that build (`checks_inputs_of`).
    #[serde(default)]
    checks_inputs_of: Option<String>,
}

#[derive(Deserialize)]
struct RawDefinitions {
    #[serde(default)]
    jobs: Vec<RawJob>,
    #[serde(default)]
    groups: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    hub_files: Vec<String>,
}

/// Builds `Catalog` from root definitions, per-app definitions
/// (`apps/<id>/TestJobDefinitions.json`, ordered as their jobs follow SeedDesk's), and `tjm.json`
/// bytes-or-error entries for `files`.
pub fn resolve(
    definitions: &[u8],
    apps: &[(String, Vec<u8>)],
    files: &[String],
    mappings: &BTreeMap<String, Result<Vec<u8>, String>>,
) -> Result<Catalog> {
    let document: serde_json::Value =
        serde_json::from_slice(definitions).with_context(|| format!("parse {DEFINITIONS_FILE}"))?;
    let root: RawDefinitions = serde_json::from_value(document.clone())
        .with_context(|| format!("parse {DEFINITIONS_FILE}"))?;
    let mut groups = root.groups;
    let mut raw_jobs: Vec<(RawJob, Option<String>)> =
        root.jobs.into_iter().map(|job| (job, None)).collect();
    for (path, bytes) in apps {
        let app: serde_json::Value =
            serde_json::from_slice(bytes).with_context(|| format!("parse {path}"))?;
        let app = super::app_template::expanded(&document, path, app)?;
        let app: RawDefinitions =
            serde_json::from_value(app).with_context(|| format!("parse {path}"))?;
        let own: BTreeSet<&str> = app.jobs.iter().map(|job| job.id.as_str()).collect();
        // An app's members join the root group of that name; a group the
        // root does not define, or a member the app does not declare, joins
        // nothing, as the gate refuses both.
        for (name, members) in &app.groups {
            if let Some(group) = groups.get_mut(name) {
                group.extend(
                    members
                        .iter()
                        .filter(|member| own.contains(member.as_str()))
                        .cloned(),
                );
            }
        }
        raw_jobs.extend(app.jobs.into_iter().map(|job| (job, Some(path.clone()))));
    }

    let mut index: HashMap<String, usize> = HashMap::new();
    let mut jobs: Vec<CatalogJob> = Vec::new();
    let mut dependencies: Vec<Vec<String>> = Vec::new();
    let mut built_when_needed: Vec<bool> = Vec::new();
    let mut checked: Vec<Option<String>> = Vec::new();
    for (raw, declared_in) in raw_jobs {
        if index.contains_key(&raw.id) {
            continue;
        }
        index.insert(raw.id.clone(), jobs.len());
        dependencies.push(raw.depends_on);
        built_when_needed.push(raw.built_when_needed);
        checked.push(raw.checks_inputs_of);
        jobs.push(CatalogJob {
            id: raw.id,
            kind: raw.kind,
            description: raw.description,
            needs: Vec::new(),
            needed_by: Vec::new(),
            skip_hashing: raw.skip_hashing,
            groups: Vec::new(),
            declared_in,
            named_by: 0,
            started_by: 0,
        });
    }
    let members = |name: &str| -> Vec<usize> {
        groups
            .get(name)
            .map(|members| {
                members
                    .iter()
                    .filter_map(|member| index.get(member).copied())
                    .collect()
            })
            .unwrap_or_default()
    };
    for (job, names) in dependencies.iter().enumerate() {
        let mut needs = Vec::new();
        for name in names {
            let resolved = match name.strip_prefix(GROUP_PREFIX) {
                Some(group) => members(group),
                None => index.get(name).copied().into_iter().collect(),
            };
            for dependency in resolved {
                if dependency != job && !needs.contains(&dependency) {
                    needs.push(dependency);
                }
            }
        }
        jobs[job].needs = needs;
    }
    let mut needed_by: Vec<Vec<usize>> = vec![Vec::new(); jobs.len()];
    for (job, entry) in jobs.iter().enumerate() {
        for &dependency in &entry.needs {
            needed_by[dependency].push(job);
        }
    }
    for (entry, dependents) in jobs.iter_mut().zip(needed_by) {
        entry.needed_by = dependents;
    }
    for (name, group) in &groups {
        for member in group {
            if let Some(&job) = index.get(member) {
                if !jobs[job].groups.contains(name) {
                    jobs[job].groups.push(name.clone());
                }
            }
        }
    }
    let closures = dependency_closures(&jobs);
    let mut checks: Vec<Vec<usize>> = vec![Vec::new(); jobs.len()];
    for (job, target) in checked.iter().enumerate() {
        if let Some(&target) = target.as_ref().and_then(|target| index.get(target)) {
            checks[target].push(job);
        }
    }

    let mut entries: BTreeMap<String, Result<(Vec<String>, bool), String>> = BTreeMap::new();
    let mut unreadable: BTreeMap<String, String> = BTreeMap::new();
    for (path, document) in mappings {
        let directory = directory_of(path);
        match document
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|bytes| parse_mapping(bytes.as_slice()))
        {
            Ok(parsed) => {
                for (name, entry) in parsed {
                    let full = if directory.is_empty() {
                        name
                    } else {
                        format!("{directory}/{name}")
                    };
                    entries.insert(full, entry);
                }
            }
            Err(reason) => {
                unreadable.insert(directory.to_owned(), reason);
            }
        }
    }

    let hubs: BTreeSet<&str> = root.hub_files.iter().map(String::as_str).collect();
    let tracked: BTreeSet<&str> = files.iter().map(String::as_str).collect();
    let mut catalog_files = Vec::with_capacity(tracked.len());
    for path in &tracked {
        let directory = directory_of(path);
        let jobs_of_file = if is_configuration(path) {
            FileJobs::Configuration
        } else if let Some(reason) = unreadable.get(directory) {
            FileJobs::Unmapped(format!(
                "{} could not be read: {reason}",
                mapping_path(directory)
            ))
        } else if !tracked.contains(mapping_path(directory).as_str()) {
            FileJobs::Unmapped(format!(
                "its directory has no {MAPPING_FILE}, so no entry describes it"
            ))
        } else {
            match entries.get(*path) {
                None => {
                    FileJobs::Unmapped(format!("{} has no entry for it", mapping_path(directory)))
                }
                Some(Err(reason)) => FileJobs::Unmapped(format!(
                    "its entry in {} cannot be read: {reason}",
                    mapping_path(directory)
                )),
                Some(Ok((names, test))) => {
                    let hub = hubs.contains(path)
                        || hubs
                            .iter()
                            .any(|hub| hub.ends_with('/') && path.starts_with(hub));
                    let mut named = BTreeSet::new();
                    let mut named_groups = Vec::new();
                    let mut ignored = Vec::new();
                    for name in names {
                        match name.strip_prefix(GROUP_PREFIX) {
                            Some(group) if hub && groups.contains_key(group) => {
                                named.extend(members(group));
                                named_groups.push(group.to_owned());
                            }
                            Some(_) => ignored.push(name.clone()),
                            None => match index.get(name) {
                                Some(&job) => {
                                    named.insert(job);
                                }
                                None => ignored.push(name.clone()),
                            },
                        }
                    }
                    for name in names {
                        if let Some(&job) = index.get(name) {
                            jobs[job].named_by += 1;
                        }
                    }
                    // Starts only directly named non-`built_when_needed` jobs plus `checks`
                    // standing in for named builds; `built_when_needed` builds run only if a
                    // started job needs them.
                    let named: BTreeSet<usize> = named
                        .iter()
                        .copied()
                        .filter(|job| !built_when_needed[*job])
                        .chain(named.iter().flat_map(|job| checks[*job].iter().copied()))
                        .collect();
                    let needed: BTreeSet<usize> = named
                        .iter()
                        .flat_map(|job| closures[*job].iter().copied())
                        .filter(|job| !named.contains(job))
                        .collect();
                    for &job in named.iter().chain(&needed) {
                        jobs[job].started_by += 1;
                    }
                    FileJobs::Mapped {
                        named: named.into_iter().collect(),
                        needed: needed.into_iter().collect(),
                        groups: named_groups,
                        ignored,
                        hub,
                        test: *test,
                    }
                }
            }
        };
        catalog_files.push(CatalogFile {
            path: (*path).to_owned(),
            jobs: jobs_of_file,
        });
    }
    let mut ranking: Vec<usize> = (0..catalog_files.len()).collect();
    ranking.sort_by(|left, right| {
        let (left, right) = (&catalog_files[*left], &catalog_files[*right]);
        // `None` orders before every count, so the larger first puts the
        // files without one last.
        right
            .count()
            .cmp(&left.count())
            .then_with(|| left.path.cmp(&right.path))
    });
    Ok(Catalog {
        jobs,
        files: catalog_files,
        ranking,
    })
}

fn dependency_closures(jobs: &[CatalogJob]) -> Vec<Vec<usize>> {
    (0..jobs.len())
        .map(|job| {
            let mut seen = BTreeSet::new();
            let mut pending = jobs[job].needs.clone();
            while let Some(dependency) = pending.pop() {
                if dependency != job && seen.insert(dependency) {
                    pending.extend(&jobs[dependency].needs);
                }
            }
            seen.into_iter().collect()
        })
        .collect()
}

type MappingEntry = Result<(Vec<String>, bool), String>;

/// One `tjm.json`: each file name beside it, with the names its entry lists
/// and whether it marks a test file, or why that entry cannot be read.
fn parse_mapping(bytes: &[u8]) -> Result<Vec<(String, MappingEntry)>, String> {
    let document: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| format!("it is not valid JSON: {error}"))?;
    let object = document
        .as_object()
        .ok_or_else(|| "it is not a JSON object of file names".to_owned())?;
    Ok(object
        .iter()
        .map(|(name, entry)| {
            let names = entry
                .get("jobs")
                .and_then(serde_json::Value::as_array)
                .and_then(|names| {
                    names
                        .iter()
                        .map(|name| name.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                });
            let parsed = match names {
                Some(mut names) => {
                    let mut seen = BTreeSet::new();
                    names.retain(|name| seen.insert(name.clone()));
                    let test = entry
                        .get("flake")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false);
                    Ok((names, test))
                }
                None => Err("it has no list of jobs".to_owned()),
            };
            (name.clone(), parsed)
        })
        .collect())
}

fn git_stdout(repository: &Path, arguments: &[&str], description: &str) -> Result<String> {
    let output = std::process::Command::new("git")
        .arg("--no-optional-locks")
        .args(["-c", "diff.autoRefreshIndex=false"])
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .output()
        .with_context(|| format!("{description}: run git"))?;
    if !output.status.success() {
        anyhow::bail!(
            "{description} failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout).with_context(|| format!("{description}: non-UTF-8 git output"))
}

fn nul_paths(output: &str) -> impl Iterator<Item = &str> {
    output.split('\0').filter(|path| !path.is_empty())
}
