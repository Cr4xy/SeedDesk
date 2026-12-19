//! An in-memory user application layer that answers as the broker does, for
//! the tests of everything that reaches the layer: this crate's, the Mutator's
//! installer's and Settings'.
//!
//! It holds at most its limit of entries, refuses a change while it is told to
//! be busy, refuses one installing an entry with the ID or name of one of
//! SeedDesk's own apps or asking to be left out of the menus, and lays over
//! no entry once the desktop has no room for the whole layer. Installs are
//! read from the change's catalog document with only the fields the layer
//! judges; a caller that knows the catalog's whole format checks it, and each
//! executable's build, on top ([`FakeLayer::checking_executables`]).

use crate::user_layer::{
    classify_refusal, Layer, LayerChange, LayerEntry, LayerRefusal, UserLayer,
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::{Mutex, MutexGuard},
};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct FakeApplication {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub unlisted: bool,
    #[serde(default)]
    pub open_extensions: Vec<String>,
}

impl FakeApplication {
    pub fn new(identifier: &str, title: &str) -> Self {
        Self {
            id: identifier.to_owned(),
            title: title.to_owned(),
            repository: None,
            unlisted: false,
            open_extensions: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeEntry {
    pub build: String,
    pub inputs: Option<String>,
    pub application: FakeApplication,
}

#[derive(Deserialize)]
struct Catalog {
    build_id: String,
    applications: Vec<FakeApplication>,
}

/// Checks the executable a change installs for an entry against the build
/// its catalog names; answers the broker's refusal when it does not fit.
type ExecutableCheck = Box<dyn Fn(&str, &Path, &str) -> Result<(), String> + Send + Sync>;

pub struct FakeState {
    pub entries: BTreeMap<String, FakeEntry>,
    /// How many entries the layer holds at most.
    pub limit: usize,
    /// How many entries the desktop lays over beside its own.
    pub room: usize,
    pub builtins: BTreeMap<String, String>,
    /// How many more changes to refuse as busy.
    pub busy: usize,
    pub unreachable: bool,
    pub refusing: Option<String>,
    pub reads: usize,
    /// Every change asked for, answered or not.
    pub changes: Vec<LayerChange>,
    pub preview_suppressed: BTreeSet<String>,
}

impl FakeState {
    fn fits(&self, entries: &BTreeMap<String, FakeEntry>) -> bool {
        entries.len() <= self.room
    }

    fn beside_own(&self, application: &FakeApplication) -> Option<String> {
        if self.builtins.contains_key(&application.id) {
            return Some(
                "SeedDesk has an app of its own with the same ID, which an app from elsewhere may not replace"
                    .to_owned(),
            );
        }
        if let Some(own) = self
            .builtins
            .values()
            .find(|own| own.to_lowercase() == application.title.to_lowercase())
        {
            return Some(format!(
                "SeedDesk's own app \u{201c}{own}\u{201d} has the same name, which an app from elsewhere may not take"
            ));
        }
        application.unlisted.then(|| {
            "it asks to be left out of Start, search and Open with, which only SeedDesk's own programs may do".to_owned()
        })
    }

    pub fn layer(&self) -> Layer {
        let offered = self.fits(&self.entries);
        self.entries
            .iter()
            .map(|(identifier, held)| {
                (
                    identifier.clone(),
                    LayerEntry {
                        repository: held.application.repository.clone(),
                        build_id: held.build.clone(),
                        build_inputs: held.inputs.clone(),
                        offered: offered && !self.preview_suppressed.contains(identifier),
                        preview_suppressed: self.preview_suppressed.contains(identifier),
                    },
                )
            })
            .collect()
    }
}

/// In-memory thread-safe layer; shared across threads because the page owning it is handed to its
/// form's actor.
pub struct FakeLayer {
    state: Mutex<FakeState>,
    check: Option<ExecutableCheck>,
}

impl FakeLayer {
    pub fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(FakeState {
                entries: BTreeMap::new(),
                limit,
                room: limit,
                builtins: BTreeMap::new(),
                busy: 0,
                unreachable: false,
                refusing: None,
                reads: 0,
                changes: Vec::new(),
                preview_suppressed: BTreeSet::new(),
            }),
            check: None,
        }
    }

    /// This layer, checking each executable a change installs with `check`
    /// (the entry's ID, its executable and the catalog's build), as the
    /// broker reads the build an executable carries before it installs it.
    pub fn checking_executables(
        mut self,
        check: impl Fn(&str, &Path, &str) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.check = Some(Box::new(check));
        self
    }

    /// The layer's state, to arrange or look at. Held across another call
    /// of this layer, it blocks that call.
    pub fn state(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap()
    }

    pub fn builds(&self) -> BTreeMap<String, String> {
        self.state()
            .entries
            .iter()
            .map(|(identifier, held)| (identifier.clone(), held.build.clone()))
            .collect()
    }

    pub fn changes(&self) -> usize {
        self.state().changes.len()
    }

    /// Put `application` into the layer at `build`, as something other than
    /// these tests installed it.
    pub fn hold(&self, application: FakeApplication, build: &str, inputs: Option<&str>) {
        self.state().entries.insert(
            application.id.clone(),
            FakeEntry {
                build: build.to_owned(),
                inputs: inputs.map(str::to_owned),
                application,
            },
        );
    }

    #[track_caller]
    pub fn mutate_entry(&self, identifier: &str, edit: impl FnOnce(&mut FakeEntry)) {
        edit(self.state().entries.get_mut(identifier).unwrap());
    }

    pub fn install_elsewhere(&self, count: usize) {
        for index in 0..count {
            self.hold(
                FakeApplication::new(&format!("elsewhere-{index}"), &format!("Elsewhere {index}")),
                "installed-by-hand",
                None,
            );
        }
    }
}

impl UserLayer for FakeLayer {
    fn read(&self) -> Result<Layer, LayerRefusal> {
        let mut state = self.state();
        if state.unreachable {
            return Err(LayerRefusal::Unreachable(
                "the control socket is not there".to_owned(),
            ));
        }
        state.reads += 1;
        Ok(state.layer())
    }

    fn change(&self, change: &LayerChange) -> Result<Layer, LayerRefusal> {
        let mut state = self.state();
        if state.unreachable {
            return Err(LayerRefusal::Unreachable(
                "the control socket is not there".to_owned(),
            ));
        }
        state.changes.push(change.clone());
        if state.busy > 0 {
            state.busy -= 1;
            return Err(classify_refusal(
                "a desktop or application-registry change is already armed or being prepared; change the user applications after it finishes".to_owned(),
            ));
        }
        if let Some(reason) = &state.refusing {
            return Err(classify_refusal(reason.clone()));
        }
        let mut entries = state.entries.clone();
        for identifier in &change.removed {
            if entries.remove(identifier).is_none() {
                return Err(classify_refusal(format!(
                    "user application {identifier:?} is not installed"
                )));
            }
        }
        if let Some(path) = &change.catalog {
            let catalog: Catalog = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            let catalogued = catalog
                .applications
                .iter()
                .map(|application| application.id.clone())
                .collect::<BTreeSet<_>>();
            assert_eq!(
                catalogued,
                change.applications.keys().cloned().collect(),
                "the catalog describes exactly what is installed"
            );
            let refused = catalog
                .applications
                .iter()
                .filter_map(|application| {
                    let why = state.beside_own(application)?;
                    Some(format!(
                        "user application {:?} may not stand beside SeedDesk's own applications: {why}",
                        application.id
                    ))
                })
                .collect::<Vec<_>>();
            if !refused.is_empty() {
                return Err(classify_refusal(refused.join("\n")));
            }
            for application in catalog.applications {
                let executable = &change.applications[&application.id];
                assert!(executable.is_absolute());
                if let Some(check) = &self.check {
                    check(&application.id, executable, &catalog.build_id)
                        .map_err(classify_refusal)?;
                }
                entries.insert(
                    application.id.clone(),
                    FakeEntry {
                        build: catalog.build_id.clone(),
                        inputs: change.build_inputs.get(&application.id).cloned(),
                        application,
                    },
                );
            }
        }
        if entries.len() > state.limit {
            return Err(classify_refusal(format!(
                "the user application layer may hold at most {} applications",
                state.limit
            )));
        }
        let mut titles = BTreeSet::new();
        let mut extensions = BTreeSet::new();
        for held in entries.values() {
            let unique = titles.insert(held.application.title.to_lowercase())
                && held
                    .application
                    .open_extensions
                    .iter()
                    .all(|extension| extensions.insert(extension.clone()));
            if !unique {
                return Err(classify_refusal(
                    "the user application layer is not a valid set of applications: repository app titles must be unique ignoring letter case".to_owned(),
                ));
            }
        }
        if !state.fits(&entries) {
            if let Some(identifier) = change.applications.keys().next() {
                return Err(classify_refusal(format!(
                    "user application {identifier:?} cannot be laid over this desktop: this desktop has no room for the whole layer: the registry holds too many applications"
                )));
            }
        }
        state.entries = entries;
        Ok(state.layer())
    }
}
