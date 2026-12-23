//! The Asset Repositories page: the Git repositories whose apps SeedDesk builds and
//! offers beside its own.
//!
//! The list is the person's own configuration on this computer
//! (`seeddesk_asset_repositories::configuration`), which this page reads and
//! changes; what became of each repository — cloning, ready, a failed clone or
//! fetch, a build or an install that failed — is the status the Mutator writes
//! while it keeps the clones, and which of its apps are installed is the
//! Mutator's record of them (`seeddesk_asset_repositories::installation`).
//!
//! Each repository is either an external repository — somebody else's, which
//! is the default for one added here — or the person's own development
//! repository, which they choose deliberately on the add form or later on the
//! repository itself. Nothing from an external repository is built or
//! installed until the person approves one exact commit here, and a newer
//! commit is taken only when they press **Update**. The page says beside the
//! add form what each choice lets SeedDesk do, including that apps are not
//! kept apart from the rest of the computer yet, and asks nothing more. When
//! the Mutator finds an external repository's history rewritten, the page
//! says so and offers no update from it.
//!
//! Before an approval or an update the page shows what the commit asks for,
//! as the Mutator read it from the commit's manifests without running
//! anything, and for an update what it asks for beyond what the person
//! approved before (`super::profile`). A commit is approved only once it has
//! been read without problems, and together with what it asks for, which the
//! approvals record (`seeddesk_asset_repositories::approvals`) keeps so that
//! SeedDesk builds no later commit that asks for more without the person's
//! approval. A record that cannot be read approves nothing.
//!
//! Review lists each theme's permission requests as information. The
//! separate choices in `super::permissions` bind a decision to verified
//! content in an installed theme or a preview. Commit approval and updates
//! cannot make a decision or carry one over from another version.
//!
//! What a repository's apps save is kept by the repository's name and
//! outlives its removal. When Add would give a new repository the name of one
//! that left such data, the page says so and adds it only once the person
//! presses Add on that warning: its apps will reach that data and the files the
//! earlier apps were let open, which may be right for a fork of an abandoned
//! repository, so the page informs rather than refuses.
//!
//! Removing one takes it off the list, which is the whole of the decision:
//! SeedDesk stops offering its apps and themes at once, and ends what of it
//! runs in the background, whether or not the Mutator is open. Deleting its
//! clone, its saved sign-in and its kept builds is the Mutator's work, so
//! until that is done the page lists the repository as being removed, with
//! what of it is still installed.
//!
//! A clone can hold commits that exist only on this computer, such as work
//! landed while **Push landed work to origin** is off, and deleting it
//! deletes them for good. Then Remove asks a second time, naming how many,
//! and records the person's answer for the retirement that deletes the clone
//! (`seeddesk_asset_repositories::local_work`). Retirement counts again, so
//! work that arrived after the answer keeps the clone, and the repository
//! being removed then offers the same confirmation for what it found.

use super::permissions;
use super::profile::{self, Shown};
use seeddesk_app_services::broker_socket::{self, BrokerSocket};
use seeddesk_asset_repositories::{
    approvals::{self, installed_build_may_run, Approvals, ApprovedRepository},
    bounded_text, capabilities, channel_peers,
    configuration::{self, Configuration},
    credentials, holds,
    installation::{self, Installation},
    local_work::{self, LocalWork},
    remote, snapshot,
    status::{self, CandidateProfile, CloneState, RepositoryStatus, Status},
    theme_installation,
    user_layer::{self, UserLayer},
    Locations, RepositoryEntry, RepositoryName, RepositoryTrust,
};
use seeddesk_control_ui::{Action, Model, Row, View};
use seeddesk_ui::appearance::theme::repository::{self, AvailableThemes, CatalogueCache};
use seeddesk_ui::hidden_characters;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

/// How many removed repositories still being removed are listed one by one.
const MAX_KEPT_ROWS: usize = 16;

/// How much of what Git said is shown under a failure.
const MAX_SHOWN_DETAIL_BYTES: usize = 400;

/// The most one raw row holds, in UTF-8 bytes. Raw rows keep the data's
/// boundaries in every language, and show it with every control character
/// but the line break and every hidden character named.
pub(super) const MAX_RAW_ROW_BYTES: usize = 4096;

/// How many characters of a commit's name the page shows: enough to tell
/// commits apart and to find one in the repository's history.
const SHORT_COMMIT_CHARS: usize = 10;

/// Reserve two introductory rows, the add form (seven rows and up to four
/// for the earlier-data question) and three paging controls on every page.
const MAX_LIST_ROWS: usize = 128 - 2 - 11 - 3;

/// Share one page budget, but keep the independent theme choices below the
/// add form so loading them cannot push the form out of view.
#[derive(Default)]
struct ListPage {
    repositories: Vec<Row>,
    permissions: Vec<Row>,
}

impl ListPage {
    fn row_count(&self) -> usize {
        self.repositories.len() + self.permissions.len()
    }

    fn section(&mut self, permissions: bool) -> &mut Vec<Row> {
        if permissions {
            &mut self.permissions
        } else {
            &mut self.repositories
        }
    }
}

fn paginate(groups: Vec<Vec<Row>>, permissions: Vec<Vec<Row>>, pinned: &[Row]) -> Vec<ListPage> {
    // Reserve the complete selected group, including its usage hints.
    let budget = MAX_LIST_ROWS - pinned.len();
    let mut pages = Vec::new();
    let mut page = ListPage::default();
    let repositories = groups.len();
    for (index, group) in groups.into_iter().chain(permissions).enumerate() {
        let is_permission = index >= repositories;
        let context = group.first().map_or_else(Vec::new, |first| {
            if matches!(first.kind, seeddesk_control_ui::RowKind::Heading) {
                vec![
                    first.clone(),
                    Row::text(
                        &format!("{}:continued", first.id),
                        crate::service_locale::format(
                            "repository.details.continued",
                            &[("name", &first.label)],
                        ),
                    ),
                ]
            } else {
                vec![first.clone()]
            }
        });
        // Keep each repository or theme together when it fits on one page.
        let remaining = budget - page.row_count();
        if remaining == 0 || (group.len() <= budget && group.len() > remaining) {
            pages.push(std::mem::take(&mut page));
        }
        for row in group {
            if page.row_count() == budget {
                pages.push(std::mem::take(&mut page));
                // Context is owned presentation; raw continuation rows are
                // consumed exactly once even when a group spans pages.
                page.section(is_permission).extend(context.iter().cloned());
            }
            page.section(is_permission).push(row);
        }
    }
    if page.row_count() != 0 || pages.is_empty() {
        pages.push(page);
    }
    for page in &mut pages {
        page.repositories.splice(0..0, pinned.iter().cloned());
    }
    pages
}

/// Escapes control and hidden/bidi characters as Unicode code points (matching
/// `hidden_characters::on_one_line`), preserving `\n` only when `keep_line_break` is true.
fn push_shown(shown: &mut String, character: char, keep_line_break: bool) {
    let kept_break = keep_line_break && character == '\n';
    if !kept_break && (character.is_control() || hidden_characters::is_hidden(character)) {
        write!(shown, "{}", character.escape_unicode()).expect("writing to a string");
    } else {
        shown.push(character);
    }
}

/// Untrusted repo/Git text reaches the page only via `raw_rows`/`raw_line` (never raw `Row::text`
/// or translated sentences, to prevent spoofing/reordering UI); indents 1 step as
/// `{origin}:detail:N`.
/// Normalizes `\r\n`/`\t`, escapes other control/hidden chars, and cuts only on character
/// boundaries.
pub(super) fn raw_rows(rows: &mut Vec<Row>, origin: &str, raw: &str) {
    let raw = raw.replace("\r\n", "\n").replace('\t', " ");
    let mut row = String::new();
    let mut piece = String::new();
    let mut index = 0;
    for character in raw.chars() {
        piece.clear();
        push_shown(&mut piece, character, true);
        if row.len() + piece.len() > MAX_RAW_ROW_BYTES {
            rows.push(
                Row::text(
                    &format!("{origin}:detail:{index}"),
                    std::mem::take(&mut row),
                )
                .indented(),
            );
            index += 1;
        }
        row.push_str(&piece);
    }
    if !row.is_empty() {
        rows.push(Row::text(&format!("{origin}:detail:{index}"), row).indented());
    }
}

/// Renders `raw` as one indented row (`{origin}:detail:0`), escaping `\n` and all control/hidden
/// chars so it cannot spawn extra rows.
/// Truncates on character/escape boundaries with `…` (needed only for legacy cached manifest
/// errors).
pub(super) fn raw_line(rows: &mut Vec<Row>, origin: &str, raw: &str) {
    if raw.is_empty() {
        return;
    }
    let mut shown = String::new();
    let mut fits = 0;
    let mut piece = String::new();
    for character in raw.chars() {
        piece.clear();
        push_shown(&mut piece, character, false);
        if shown.len() + piece.len() > MAX_RAW_ROW_BYTES {
            shown.truncate(fits);
            shown.push('…');
            break;
        }
        shown.push_str(&piece);
        if shown.len() + '…'.len_utf8() <= MAX_RAW_ROW_BYTES {
            fits = shown.len();
        }
    }
    rows.push(Row::text(&format!("{origin}:detail:0"), shown).indented());
}

/// User app layer via the broker's generation-control endpoint; Settings uses it to read and
/// uninstall removed repos (`uninstall_removed`), closing each single-request connection after
/// reading the reply.
struct BrokerLayer;

/// How long writing a request may take: the broker reads it at once.
const LAYER_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// A connection to the broker, ended when dropped, so the broker never
/// waits on a half-closed one.
struct Connection(std::os::unix::net::UnixStream);

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
}

impl BrokerLayer {
    fn ask(
        &self,
        request: &serde_json::Value,
        answer_timeout: std::time::Duration,
    ) -> Result<user_layer::Layer, user_layer::LayerRefusal> {
        let connection = broker_socket::connect(BrokerSocket::GenerationControl)
            .map(Connection)
            .map_err(|error| user_layer::LayerRefusal::Unreachable(error.to_string()))?;
        user_layer::parse_answer(&user_layer::exchange(
            &connection.0,
            request,
            LAYER_WRITE_TIMEOUT,
            answer_timeout,
        )?)
    }
}

impl UserLayer for BrokerLayer {
    fn read(&self) -> Result<user_layer::Layer, user_layer::LayerRefusal> {
        self.ask(&user_layer::read_request(), user_layer::READ_ANSWER_TIMEOUT)
    }

    fn change(
        &self,
        change: &user_layer::LayerChange,
    ) -> Result<user_layer::Layer, user_layer::LayerRefusal> {
        self.ask(
            &user_layer::change_request(change),
            user_layer::CHANGE_ANSWER_TIMEOUT,
        )
    }
}

type SharedLayer = Arc<dyn UserLayer + Send + Sync>;

/// Uninstalls `name`'s apps and retires its clone/credentials unless held or moving, leaving
/// failures to the Mutator's next pass or next Add (no notice; shown in "Being removed").
/// Must run outside configuration changes because it acquires the installation and clone locks.
fn finish_removal(locations: &Locations, layer: &dyn UserLayer, name: &RepositoryName) {
    if installation::uninstall_removed(locations, layer, name).is_ok() {
        // A failure keeps the clone for the Mutator, which retires it.
        let _ = holds::retire_removed_unless_busy(locations, name);
    }
}

pub struct AssetRepositories {
    locations: Option<Locations>,
    layer: SharedLayer,
    configuration: Result<Configuration, String>,
    status: Result<Status, String>,
    /// What the person approved for each external repository, with what its
    /// commit asked for. An unreadable record approves nothing: the page
    /// says so and offers no approval until it can be read.
    approvals: Result<Approvals, String>,
    theme_grants: Result<approvals::ThemeGrants, String>,
    /// Why the list of approved theme programs cannot be read, while it
    /// cannot: it approves none then, and none can be approved.
    programs_unreadable: Option<String>,
    /// What is installed from each listed repository that has anything.
    installations: BTreeMap<RepositoryName, Installation>,
    /// The installed apps with network access that declare a message
    /// channel, from every listed repository.
    networked: Vec<channel_peers::NetworkedApp>,
    /// How the apps installed from each external repository stand against
    /// what the person approved, as the desktop treats them.
    running: BTreeMap<RepositoryName, Running>,
    /// The commit each external repository offered at the last read, so a
    /// change while the page is open can be pointed out.
    offers: BTreeMap<RepositoryName, String>,
    /// The offers that changed while the page was open, from and to, for as
    /// long as the newer one is still offered. Kept only in memory: a page
    /// opened later shows what it finds.
    offer_changed: BTreeMap<RepositoryName, (String, String)>,
    removing: BTreeMap<RepositoryName, Removing>,
    /// Why the last add or remove was not made, until the next one.
    notice: Option<crate::service_locale::DeferredText>,
    catalogue: Option<CatalogueCache>,
    themes: Arc<AvailableThemes>,
    /// Presentation only; paging never reads the catalogue or changes a
    /// repository. Locale changes retain this index and the pinned fields.
    page: usize,
    theme_review: Arc<seeddesk_wait::Shared<Option<String>>>,
    /// Counts the repositories added here. The address fields take it into
    /// their identity, so they start empty again after each add: the form
    /// keeps a field's text for as long as its identity stays the same.
    added: u32,
    /// What the next repository is added as. It starts as, and returns to
    /// after each add, an external repository: being the person's own
    /// development repository is a deliberate choice each time.
    add_trust: RepositoryTrust,
    /// Whether the first read has finished. Until then the page shows that
    /// it is reading rather than an empty list, and adds or removes nothing:
    /// a default configuration is not the person's list.
    loaded: bool,
    /// Pending Add paused because a removed repo of the same name left data/file grants that new
    /// apps would reach; cleared once accepted or cancelled.
    earlier_data: Option<EarlierData>,
    /// The listed repository Remove was pressed for whose clone holds
    /// commits only this computer has, with what was found, until the person
    /// confirms deleting them or does anything else.
    removal_question: Option<RemovalQuestion>,
}

/// A repository whose removal waits for the person to confirm deleting the
/// commits only its clone holds: those `work`'s tips reach.
struct RemovalQuestion {
    name: RepositoryName,
    work: LocalWork,
}

struct EarlierData {
    url: String,
    branch: Option<String>,
    trust: RepositoryTrust,
    name: RepositoryName,
}

impl AssetRepositories {
    pub fn new(theme_review: Arc<seeddesk_wait::Shared<Option<String>>>) -> Self {
        Self {
            theme_review,
            ..Self::at(Locations::of_this_user().ok(), Arc::new(BrokerLayer))
        }
    }

    /// Reads nothing: the page opens at once, and the form's actor reads
    /// the list with its first refresh, off the window's thread. `layer` is
    /// SeedDesk's user application layer.
    fn at(locations: Option<Locations>, layer: SharedLayer) -> Self {
        let catalogue = locations
            .as_ref()
            .map(|locations| CatalogueCache::new(locations.home().to_owned()));
        Self {
            locations,
            layer,
            configuration: Ok(Configuration::default()),
            status: Ok(Status::default()),
            approvals: Ok(Approvals::default()),
            theme_grants: Ok(approvals::ThemeGrants::default()),
            programs_unreadable: None,
            installations: BTreeMap::new(),
            networked: Vec::new(),
            running: BTreeMap::new(),
            offers: BTreeMap::new(),
            offer_changed: BTreeMap::new(),
            removing: BTreeMap::new(),
            notice: None,
            catalogue,
            themes: Arc::new(AvailableThemes::default()),
            page: 0,
            theme_review: Default::default(),
            added: 0,
            add_trust: RepositoryTrust::External,
            earlier_data: None,
            removal_question: None,
            loaded: false,
        }
    }

    fn read(&mut self) {
        if let Some(catalogue) = &mut self.catalogue {
            catalogue.refresh();
            self.themes = catalogue.snapshot();
        }
        let Some(locations) = &self.locations else {
            self.loaded = true;
            return;
        };
        let read = read_snapshot(locations);
        self.theme_grants = approvals::theme_permissions::read_under_home(locations.home())
            .map_err(|error| shown(error.to_string()));
        self.configuration = read.configuration;
        self.approvals = read.approvals;
        self.programs_unreadable = read.programs_unreadable;
        self.status = read_status(locations);
        // A record that cannot be read shows as nothing installed: the
        // Mutator that wrote it says what is wrong in the status.
        self.installations = self
            .configuration
            .iter()
            .flat_map(|configuration| &configuration.repositories)
            .filter_map(|entry| {
                installation::read(locations, &entry.name)
                    .ok()
                    .flatten()
                    .map(|installed| (entry.name.clone(), installed))
            })
            .collect();
        self.networked = self
            .installations
            .iter()
            .flat_map(|(name, installed)| {
                channel_peers::of_installation(locations, name, installed)
            })
            .collect();
        self.running = self
            .configuration
            .iter()
            .flat_map(|configuration| &configuration.repositories)
            .filter(|entry| entry.trust.is_external())
            .filter_map(|entry| {
                let installed = self.installations.get(&entry.name)?;
                let approvals = self.approvals.as_ref().ok();
                Some((
                    entry.name.clone(),
                    Running::of(locations, entry, installed, approvals),
                ))
            })
            .collect();
        let offers = self
            .configuration
            .iter()
            .flat_map(|configuration| &configuration.repositories)
            .filter(|entry| entry.trust.is_external())
            .filter_map(|entry| {
                let review = Review::of(
                    entry,
                    self.known(&entry.name),
                    self.approvals.as_ref().ok(),
                    self.programs_unreadable.is_none(),
                );
                review
                    .offered
                    .map(|offered| (entry.name.clone(), offered.to_owned()))
            })
            .collect::<BTreeMap<_, _>>();
        for (name, offered) in &offers {
            if let Some(before) = self.offers.get(name).filter(|before| *before != offered) {
                self.offer_changed
                    .insert(name.clone(), (before.clone(), offered.clone()));
            }
        }
        self.offer_changed
            .retain(|name, (_, offered)| offers.get(name) == Some(offered));
        self.offers = offers;
        self.removing = self.removing(locations);
        self.loaded = true;
    }

    /// Every repository off the list that SeedDesk has not finished removing:
    /// one whose clone the status still describes, whose installation record
    /// or saved sign-in is still kept, or whose themes are still installed.
    fn removing(&self, locations: &Locations) -> BTreeMap<RepositoryName, Removing> {
        let Ok(configuration) = &self.configuration else {
            return BTreeMap::new();
        };
        let unlisted = |name: &RepositoryName| configuration.repository(name).is_none();
        let mut removing = BTreeMap::<RepositoryName, Removing>::new();
        for (name, known) in self.status.iter().flat_map(|status| &status.repositories) {
            if unlisted(name) {
                removing.entry(name.clone()).or_default().status = Some(known.clone());
            }
        }
        for name in installation::recorded(locations).unwrap_or_default() {
            if unlisted(&name) {
                let installed = installation::read(locations, &name)
                    .ok()
                    .flatten()
                    .map(|installed| {
                        let mut titles = installed
                            .installed()
                            .map(|(_, application)| application.title.clone())
                            .collect::<Vec<_>>();
                        titles.sort_by_key(|title| title.to_lowercase());
                        titles
                    })
                    .unwrap_or_default();
                removing.entry(name).or_default().installed = installed;
            }
        }
        for name in credentials::read(locations)
            .map(|credentials| credentials.repositories.into_keys().collect::<Vec<_>>())
            .unwrap_or_default()
        {
            if unlisted(&name) {
                removing.entry(name).or_default();
            }
        }
        for theme in self
            .catalogue
            .iter()
            .flat_map(|catalogue| &catalogue.installed().themes)
        {
            if let Ok(name) = RepositoryName::parse(&theme.repository) {
                if unlisted(&name) {
                    removing
                        .entry(name)
                        .or_default()
                        .themes
                        .push(theme.theme.label.clone());
                }
            }
        }
        for name in local_work::recorded(locations).unwrap_or_default() {
            // A record without a clone is the Mutator's to forget.
            if unlisted(&name)
                && std::fs::symlink_metadata(locations.clone_directory(&name)).is_ok()
            {
                if let Some(refused) =
                    local_work::read(locations, &name).and_then(|record| record.refused)
                {
                    removing.entry(name).or_default().refused = Some(refused);
                }
            }
        }
        for removed in removing.values_mut() {
            removed.themes.sort_by_key(|label| label.to_lowercase());
        }
        removing
    }

    fn url_field(&self) -> String {
        format!("url-{}", self.added)
    }

    fn branch_field(&self) -> String {
        format!("branch-{}", self.added)
    }

    fn known(&self, name: &RepositoryName) -> Option<&RepositoryStatus> {
        self.status
            .as_ref()
            .ok()
            .and_then(|status| status.repositories.get(name))
    }
}

/// An address a hand-edited list holds with its sign-in is shown without it.
pub(super) fn shown(error: String) -> String {
    credentials::redact(&error).into_owned()
}

/// The list and what the person approved, read together as the page shows
/// them, addresses without a sign-in.
struct Read {
    configuration: Result<Configuration, String>,
    approvals: Result<Approvals, String>,
    programs_unreadable: Option<String>,
}

fn read_snapshot(locations: &Locations) -> Read {
    match snapshot::read_whole(locations) {
        Ok(snapshot) => Read {
            configuration: snapshot
                .configuration
                .map(|mut configuration| {
                    for entry in &mut configuration.repositories {
                        entry.url = credentials::redact(&entry.url).into_owned();
                    }
                    configuration
                })
                .map_err(|error| shown(error.to_string())),
            approvals: snapshot.approvals.map_err(|error| shown(error.to_string())),
            programs_unreadable: snapshot
                .theme_modules
                .err()
                .map(|error| shown(error.to_string())),
        },
        Err(error) => Read {
            configuration: Err(shown(error.to_string())),
            approvals: Err(shown(error.to_string())),
            programs_unreadable: None,
        },
    }
}

fn read_status(locations: &Locations) -> Result<Status, String> {
    status::read(locations)
        .map(|mut status| {
            status
                .repositories
                .values_mut()
                .for_each(RepositoryStatus::redact);
            status
        })
        .map_err(|error| shown(error.to_string()))
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

#[derive(Debug, Default)]
struct Removing {
    status: Option<RepositoryStatus>,
    /// The titles of its apps still installed, as a person reads them.
    installed: Vec<String>,
    themes: Vec<String>,
    /// The commits only its clone holds that keep it, as its retirement
    /// last found them, until the person confirms deleting them.
    refused: Option<LocalWork>,
}

fn removing_rows(name: &RepositoryName, removing: &Removing) -> Vec<Row> {
    let mut rows = removed_rows(name, removing);
    if let Some(refused) = &removing.refused {
        let count = seeddesk_app_services::regional::integer(refused.commits);
        rows.push(Row::text(
            &format!("kept:{name}:local-work"),
            crate::service_locale::plural(
                "repository.removing.local_work",
                refused.commits,
                &[("count", &count)],
            ),
        ));
        rows.push(Row::button(
            format!("remove-kept:{name}"),
            crate::service_locale::plural(
                "repository.removing.local_work.confirm",
                refused.commits,
                &[("count", &count)],
            ),
            true,
        ));
    }
    rows
}

fn removed_rows(name: &RepositoryName, removing: &Removing) -> Vec<Row> {
    let origin = format!("kept:{name}");
    let message = removing
        .status
        .as_ref()
        .filter(|known| known.state == CloneState::Retiring)
        .and_then(|known| known.message.as_deref());
    let mut rows = vec![Row::text(
        &origin,
        crate::service_locale::format(
            "{name}: {value}",
            &[
                ("name", name.as_ref()),
                ("value", crate::service_locale::text("repository.removing")),
            ],
        ),
    )];
    if let Some(message) = message {
        raw_rows(&mut rows, &origin, message);
    }
    for (kind, titles, label) in [
        (
            "installed",
            &removing.installed,
            "repository.removing.installed.follow",
        ),
        (
            "themes",
            &removing.themes,
            "repository.removing.themes.follow",
        ),
    ] {
        if !titles.is_empty() {
            let list = format!("{origin}:{kind}");
            rows.push(Row::text(&list, crate::service_locale::text(label)));
            raw_rows(&mut rows, &list, &titles.join(", "));
        }
    }
    rows
}

fn describe(
    entry: &RepositoryEntry,
    known: Option<&RepositoryStatus>,
    installed: Option<&Installation>,
) -> String {
    let branch = match (
        &entry.branch,
        known.and_then(|known| known.branch.as_deref()),
    ) {
        (Some(branch), _) => {
            crate::service_locale::format("branch “{branch}”", &[("branch", branch)])
        }
        (None, Some(branch)) => {
            crate::service_locale::format("its default branch, “{branch}”", &[("branch", branch)])
        }
        (None, None) => crate::service_locale::text("its default branch").to_owned(),
    };
    let mut state = state_text(known).to_owned();
    if let Some(installed) = installed.and_then(installed_apps) {
        state.push(' ');
        state.push_str(&installed);
    }
    crate::service_locale::format(
        "{value}, {branch}. {state}",
        &[
            ("value", &entry.url),
            ("branch", &branch),
            ("state", &state),
        ],
    )
}

/// The reports a repository's description names: every failure, and what the
/// theme installer says of installed themes waiting for their update, which
/// is no failure and has a detail only then.
fn shown_reports(known: &RepositoryStatus) -> impl Iterator<Item = &status::Report> {
    known
        .reports
        .iter()
        .filter(|(kind, report)| report.failed || (*kind == "themes" && report.detail.is_some()))
        .map(|(_, report)| report)
}

/// Pre-checks raw byte budget (including repeated unoffered IDs and separators) before calling
/// bounded formatters, ensuring EN/DE templates fit Form rows without misclassifying formatter
/// errors as external text.
fn compact_fits(raw_bytes: usize) -> bool {
    static OVERHEAD: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    if raw_bytes > 1024 {
        return false;
    }
    let templates: &[(&str, &[(&str, &str)])] = &[
        ("branch “{branch}”", &[("branch", "")]),
        ("its default branch, “{branch}”", &[("branch", "")]),
        ("its default branch", &[]),
        (
            "{value}, {branch}. {state}",
            &[("value", ""), ("branch", ""), ("state", "")],
        ),
        ("Installed: {value}.", &[("value", "")]),
        (
            " This desktop does not offer {unoffered} now; it does once it has room.",
            &[("unoffered", "")],
        ),
        ("{value} and {last}", &[("value", ""), ("last", "")]),
        ("{value} and {last}", &[("value", ""), ("last", "")]),
        (
            "Waiting to be cloned, which SeedDesk does while the Mutator is open.",
            &[],
        ),
        ("Cloning now.", &[]),
        ("Ready. This branch has no commits yet.", &[]),
        ("Ready.", &[]),
        ("The clone failed.", &[]),
        ("The last fetch failed.", &[]),
        ("Removed from the list.", &[]),
    ];
    let overhead = OVERHEAD.get_or_init(|| {
        [
            seeddesk_locale::Language::English,
            seeddesk_locale::Language::German,
        ]
        .into_iter()
        .map(|language| {
            templates
                .iter()
                .map(|(key, arguments)| {
                    crate::service_locale::CATALOG
                        .format(language, key, arguments, None)
                        .unwrap_or_else(|_| {
                            panic!("invalid Settings service message settings.services:{key}")
                        })
                        .len()
                })
                .sum::<usize>()
        })
        .max()
        .unwrap_or_default()
    });
    raw_bytes + *overhead <= MAX_RAW_ROW_BYTES
}

/// Checks whether the summary fits as one sentence; only address, branch, and checked IDs may
/// appear unescaped here.
/// Any new external text must go through `capabilities::fits_in_a_sentence` or `reported_rows`.
fn description_fits(
    entry: &RepositoryEntry,
    known: Option<&RepositoryStatus>,
    installed: Option<&Installation>,
) -> bool {
    let branch = entry
        .branch
        .as_deref()
        .or_else(|| known.and_then(|known| known.branch.as_deref()));
    if !capabilities::fits_in_a_sentence(&entry.url)
        || !branch.is_none_or(capabilities::fits_in_a_sentence)
    {
        return false;
    }
    let identifiers = installed.map_or(0, |installed| {
        installed
            .installed()
            .map(|(id, app)| (id.len() + 2) * if app.offered { 1 } else { 2 })
            .sum::<usize>()
    });
    compact_fits(entry.url.len() + branch.map_or(0, str::len) + identifiers)
}

fn state_text(known: Option<&RepositoryStatus>) -> &'static str {
    let key = match known.map(|known| known.state) {
        None => "Waiting to be cloned, which SeedDesk does while the Mutator is open.",
        Some(CloneState::Cloning) => "Cloning now.",
        Some(CloneState::Ready)
            if known.is_some_and(|known| known.head.is_none() && known.upstream.is_none()) =>
        {
            "Ready. This branch has no commits yet."
        }
        Some(CloneState::Ready) => "Ready.",
        Some(CloneState::CloneFailed) => "The clone failed.",
        Some(CloneState::FetchFailed) => "The last fetch failed.",
        Some(CloneState::Retiring) => "Removed from the list.",
    };
    crate::service_locale::text(key)
}

fn reported_rows(rows: &mut Vec<Row>, origin: &str, known: Option<&RepositoryStatus>) {
    let Some(known) = known else { return };
    if matches!(
        known.state,
        CloneState::CloneFailed | CloneState::FetchFailed | CloneState::Retiring
    ) {
        if let Some(message) = &known.message {
            raw_rows(rows, origin, message);
        }
    }
    if matches!(
        known.state,
        CloneState::CloneFailed | CloneState::FetchFailed
    ) {
        if let Some(detail) = &known.detail {
            let git = format!("{origin}:git");
            rows.push(Row::text(
                &git,
                crate::service_locale::text("repository.git.detail"),
            ));
            // Retain the pre-existing Git excerpt at its original boundary.
            raw_rows(rows, &git, &bounded_text(detail, MAX_SHOWN_DETAIL_BYTES));
        }
    }
    for (index, report) in shown_reports(known).enumerate() {
        let report_origin = format!("{origin}:report:{index}");
        if report.failed {
            rows.push(Row::text(
                &report_origin,
                crate::service_locale::text("repository.operation.failed"),
            ));
        }
        raw_rows(rows, &report_origin, &report.message);
    }
}

fn description_rows(
    entry: &RepositoryEntry,
    known: Option<&RepositoryStatus>,
    installed: Option<&Installation>,
) -> Vec<Row> {
    let origin = format!("state:{}", entry.name);
    // A status about another address is about the clone before an edit.
    let known = known.filter(|known| known.url == entry.url);
    let status = format!("{origin}:status");
    if description_fits(entry, known, installed) {
        let mut rows = vec![Row::text(&origin, describe(entry, known, installed))];
        reported_rows(&mut rows, &status, known);
        return rows;
    }
    let mut rows = vec![Row::text(
        &origin,
        crate::service_locale::text("repository.details.follow"),
    )];
    let address = format!("{origin}:address");
    rows.push(Row::text(
        &address,
        crate::service_locale::text("repository.address.follow"),
    ));
    raw_rows(&mut rows, &address, &entry.url);
    let branch = format!("{origin}:branch");
    if let Some(value) = &entry.branch {
        rows.push(Row::text(
            &branch,
            crate::service_locale::text("repository.branch.follow"),
        ));
        raw_rows(&mut rows, &branch, value);
    } else if let Some(value) = known.and_then(|known| known.branch.as_deref()) {
        rows.push(Row::text(
            &branch,
            crate::service_locale::text("repository.default_branch.follow"),
        ));
        raw_rows(&mut rows, &branch, value);
    } else {
        rows.push(Row::text(
            &branch,
            crate::service_locale::text("repository.default_branch"),
        ));
    }
    rows.push(Row::text(&status, state_text(known)));
    reported_rows(&mut rows, &status, known);
    if let Some(installed) = installed {
        let mut apps = installed
            .installed()
            .map(|(_, app)| app)
            .collect::<Vec<_>>();
        apps.sort_by_key(|app| app.title.to_lowercase());
        if !apps.is_empty() {
            let list = format!("{origin}:installed");
            rows.push(Row::text(
                &list,
                crate::service_locale::text("repository.installed.follow"),
            ));
            raw_rows(
                &mut rows,
                &list,
                &apps
                    .iter()
                    .map(|app| app.title.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            let unoffered = apps
                .iter()
                .filter(|app| !app.offered)
                .map(|app| app.title.as_str())
                .collect::<Vec<_>>();
            if !unoffered.is_empty() {
                let list = format!("{origin}:unoffered");
                rows.push(Row::text(
                    &list,
                    crate::service_locale::text("repository.unoffered.follow"),
                ));
                raw_rows(&mut rows, &list, &unoffered.join(", "));
            }
        }
    }
    rows
}

/// Which of a repository's apps are installed, by identifier, or `None` when
/// none is.
fn installed_apps(installation: &Installation) -> Option<String> {
    let installed = installation.installed().collect::<Vec<_>>();
    if installed.is_empty() {
        return None;
    }
    let identifiers = |offered: Option<bool>| {
        listing(
            &installed
                .iter()
                .filter(|(_, application)| {
                    offered.is_none_or(|offered| application.offered == offered)
                })
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
        )
    };
    let mut text =
        crate::service_locale::format("Installed: {value}.", &[("value", &identifiers(None)?)]);
    if let Some(unoffered) = identifiers(Some(false)) {
        text.push_str(&crate::service_locale::format(
            " This desktop does not offer {unoffered} now; it does once it has room.",
            &[("unoffered", &unoffered)],
        ));
    }
    Some(text)
}

fn listing(items: &[&str]) -> Option<String> {
    match items {
        [] => None,
        [only] => Some((*only).to_owned()),
        [rest @ .., last] => Some(crate::service_locale::format(
            "{value} and {last}",
            &[("value", &rest.join(", ")), ("last", last)],
        )),
    }
}

fn address_refusal(refusal: &remote::Refusal) -> crate::service_locale::DeferredText {
    use remote::Refusal;
    match refusal {
        Refusal::Unencrypted { scheme } => crate::service_locale::deferred("“{scheme}://” addresses are not encrypted, so anyone between this computer and the repository could change the apps SeedDesk builds or read a sign-in. Use the repository's https:// or SSH address.", &[("scheme", scheme)]),
        Refusal::Unsupported { scheme } => crate::service_locale::deferred("SeedDesk reaches a repository only at an https://, ssh://, file:// or user@host:path address, or in a folder on this computer, and “{scheme}://” is none of these.", &[("scheme", scheme)]),
        Refusal::RemoteHelper { helper } => crate::service_locale::deferred("SeedDesk does not hand a repository's address to another program with “{helper}::”. Use the repository's https:// or SSH address.", &[("helper", helper)]),
        Refusal::Password => crate::service_locale::deferred("This address holds a password, which SeedDesk takes out of an https:// address only. Use the https:// address, or sign in with an SSH key or your own Git credential helper.", &[]),
    }
}

fn change_error(
    error: configuration::ChangeError,
    url: &str,
    branch: Option<&str>,
) -> crate::service_locale::DeferredText {
    use configuration::ChangeError;
    match error {
        ChangeError::Url(_) if url.trim().is_empty() => crate::service_locale::deferred("Enter the repository's address.", &[]),
        ChangeError::Url(_) => crate::service_locale::deferred("Enter a Git repository address of at most {count} bytes, without control characters or a leading dash.", &[("count", &configuration::MAX_URL_BYTES.to_string())]),
        ChangeError::Address(refusal) => address_refusal(&refusal),
        ChangeError::Branch(_) if branch.unwrap_or_default().len() > 1024 => crate::service_locale::with_detail("repository.branch.invalid", branch.unwrap_or_default()),
        ChangeError::Branch(_) => crate::service_locale::deferred("“{branch}” is not a branch name Git accepts.", &[("branch", branch.unwrap_or_default())]),
        ChangeError::AlreadyListed(name) => crate::service_locale::deferred("That repository is already in the list, as “{name}”.", &[("name", name.as_str())]),
        ChangeError::Full => crate::service_locale::deferred("The list already holds the {count} repositories SeedDesk keeps. Remove one first.", &[("count", &configuration::MAX_REPOSITORIES.to_string())]),
        ChangeError::Signin(_) => crate::service_locale::deferred("SeedDesk cannot safely take the sign-in out of this address: it holds an encoded control character, is not valid text, or names another address with a sign-in.", &[]),
        ChangeError::Unreadable(error) => crate::service_locale::with_detail("repository.change.unreadable", credentials::redact(&error.to_string()).into_owned()),
        ChangeError::Io(error) => crate::service_locale::with_detail("repository.change.unsaved", error.to_string()),
        ChangeError::Credentials(error) => crate::service_locale::with_detail("repository.change.signin_unsaved", error.to_string()),
        // The page approves only a commit the status names in full, so this
        // says what went wrong without the parser's own words.
        ChangeError::Commit(_) => crate::service_locale::deferred("repository.change.commit", &[]),
        // Reached once the cleanup Add makes first has been done, when the
        // record is back: the Mutator is installing or removing.
        ChangeError::EarlierInstallation { name, unreadable: None, .. } => earlier_installation_busy(&name),
        ChangeError::EarlierInstallation { name, unreadable: Some(detail), folder } => earlier_installation_unreadable(&name, &folder, detail),
    }
}

fn earlier_installation_busy(name: &RepositoryName) -> crate::service_locale::DeferredText {
    crate::service_locale::deferred(
        "repository.add.earlier_installation.busy",
        &[("name", name.as_str())],
    )
}

/// Reports an unreadable earlier installation record (`folder` with manual removal steps); `folder`
/// is an argument rather than a second detail because each `raw_rows` detail renders as its own
/// group.
fn earlier_installation_unreadable(
    name: &RepositoryName,
    folder: &std::path::Path,
    detail: String,
) -> crate::service_locale::DeferredText {
    crate::service_locale::deferred(
        "repository.add.earlier_installation.unreadable",
        &[
            ("name", name.as_str()),
            ("folder", &folder.display().to_string()),
        ],
    )
    .with_raw_detail(shown(detail))
}

/// Approval state of an external repository derived from the approved commit and Mutator status;
/// accepts only full commit names so nothing else is ever shown, offered, or approved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Approval<'a> {
    /// The branch no longer continues the commit SeedDesk last knew it at.
    /// SeedDesk refused the rewritten history, and the page offers nothing
    /// from it.
    Rewritten {
        expected: &'a str,
        found: &'a str,
        approved: Option<&'a str>,
    },
    /// Nothing is approved, so nothing is built or installed. `newest` is the
    /// commit the person can approve once the clone has one.
    Waiting {
        newest: Option<&'a str>,
    },
    UpdateAvailable {
        approved: &'a str,
        newest: &'a str,
    },
    /// The approved commit is not checked out yet: the Mutator is moving the
    /// clone to it and building it.
    Applying {
        approved: &'a str,
    },
    Current {
        approved: &'a str,
    },
}

impl<'a> Approval<'a> {
    fn of(entry: &'a RepositoryEntry, known: Option<&'a RepositoryStatus>) -> Self {
        let full = |commit: Option<&'a str>| {
            commit.filter(|commit| configuration::is_valid_commit(commit))
        };
        // A status about another address is about the clone before an edit.
        let known = known.filter(|known| known.url == entry.url);
        let approved = full(entry.approved_commit.as_deref());
        if let Some(rewritten) = known.and_then(|known| known.history_rewritten.as_ref()) {
            if let (Some(expected), Some(found)) = (
                full(Some(rewritten.expected.as_str())),
                full(Some(rewritten.found.as_str())),
            ) {
                return Self::Rewritten {
                    expected,
                    found,
                    approved,
                };
            }
        }
        // Only a clone that is there has a commit to offer.
        let usable = known.filter(|known| {
            matches!(known.state, CloneState::Ready | CloneState::FetchFailed)
                && known.history_rewritten.is_none()
        });
        let head = usable.and_then(|known| full(known.head.as_deref()));
        let newest = usable
            .and_then(|known| full(known.upstream.as_deref()))
            .or(head);
        match approved {
            None => Self::Waiting { newest },
            Some(approved) => match newest {
                Some(newest) if newest != approved => Self::UpdateAvailable { approved, newest },
                _ if head != Some(approved) => Self::Applying { approved },
                _ => Self::Current { approved },
            },
        }
    }

    fn offered(self) -> Option<&'a str> {
        match self {
            Self::Waiting { newest } => newest,
            Self::UpdateAvailable { newest, .. } => Some(newest),
            Self::Rewritten { .. } | Self::Applying { .. } | Self::Current { .. } => None,
        }
    }

    fn approved(self) -> Option<&'a str> {
        match self {
            Self::Waiting { .. } => None,
            Self::Rewritten { approved, .. } => approved,
            Self::UpdateAvailable { approved, .. }
            | Self::Applying { approved }
            | Self::Current { approved } => Some(approved),
        }
    }
}

fn short_commit(commit: &str) -> String {
    commit.chars().take(SHORT_COMMIT_CHARS).collect()
}

/// Decision state for an external repository's approve button; shared by rendering and press
/// handling (which recomputes it from disk) so UI and enforcement use identical rules.
#[derive(Clone, Copy, Debug)]
struct Review<'a> {
    approval: Approval<'a>,
    /// The commit a press approves, if any: the offered one, or the approved
    /// one again when nothing records what it asks for.
    offered: Option<&'a str>,
    /// What the Mutator read from `offered`'s manifests, once it has.
    candidate: Option<&'a CandidateProfile>,
    record: Option<&'a ApprovedRepository>,
    /// Whether the approvals record could be read. Unreadable, it approves
    /// nothing.
    readable: bool,
    /// Whether the list of approved theme programs could be read. While it
    /// cannot, no commit bringing a program can be approved.
    programs_readable: bool,
    rewritten: bool,
}

impl<'a> Review<'a> {
    fn of(
        entry: &'a RepositoryEntry,
        known: Option<&'a RepositoryStatus>,
        approvals: Option<&'a Approvals>,
        programs_readable: bool,
    ) -> Self {
        let approval = Approval::of(entry, known);
        // A status about another address is about the clone before an edit.
        let known = known.filter(|known| known.url == entry.url);
        let record = approvals.and_then(|approvals| approvals.repository(&entry.name));
        let readable = approvals.is_some();
        let inspected = |commit: &str| {
            known?
                .candidate_profile
                .as_ref()
                .filter(|candidate| candidate.commit == commit)
        };
        // Legacy commits approved without a recorded capability profile or without recorded
        // theme-program approvals build/run nothing until reviewed and re-approved.
        let unseen = |approved: &str| match record {
            None => true,
            Some(record) => {
                programs_readable
                    && record.commit == approved
                    && inspected(approved).is_some_and(|candidate| {
                        !candidate
                            .profile
                            .unapproved_theme_modules(&record.theme_modules)
                            .is_empty()
                    })
            }
        };
        let offered = approval.offered().or(match approval {
            Approval::Current { approved } | Approval::Applying { approved }
                if readable && unseen(approved) =>
            {
                Some(approved)
            }
            _ => None,
        });
        let candidate = offered.and_then(inspected);
        Self {
            approval,
            offered,
            candidate,
            record,
            readable,
            programs_readable,
            rewritten: known.is_some_and(|known| known.history_rewritten.is_some()),
        }
    }

    fn approvable(self) -> Option<(&'a str, &'a CandidateProfile)> {
        let candidate = self
            .candidate
            .filter(|candidate| candidate.profile.problems.is_empty())
            .filter(|candidate| {
                self.programs_readable || candidate.profile.theme_modules.is_empty()
            })?;
        (self.readable && !self.rewritten).then_some((self.offered?, candidate))
    }

    /// Whether a press approves the commit already approved, again.
    fn again(self) -> bool {
        self.offered.is_some() && self.offered == self.approval.approved()
    }
}

/// How installed builds from an external repo compare against the approved commit's record; mirrors
/// the broker's `installed_build_may_run` rule (builds run only while requesting no more than
/// approved).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Running {
    any: bool,
    /// Each commit installed builds were made from other than the approved
    /// one, with whether all of its apps keep running meanwhile. A build
    /// whose declarations cannot be read is left out rather than guessed.
    other: BTreeMap<String, bool>,
    /// Whether an app built from the approved commit itself does not run,
    /// because it asks for more than the record allows it.
    approved_withheld: bool,
}

impl Running {
    fn of(
        locations: &Locations,
        entry: &RepositoryEntry,
        installation: &Installation,
        approvals: Option<&Approvals>,
    ) -> Self {
        let approved = entry
            .approved_commit
            .as_deref()
            .filter(|commit| configuration::is_valid_commit(commit));
        let record = approvals.and_then(|approvals| approvals.repository(&entry.name));
        let mut running = Self::default();
        for (identifier, application) in installation.installed() {
            running.any = true;
            let Some(installed) = application.installed.as_deref() else {
                continue;
            };
            if Some(installed) == approved {
                let runs =
                    installation::installed_asks(locations, &entry.name, identifier, application)
                        .map(|asks| {
                            installed_build_may_run(approved, record, identifier, installed, &asks)
                        });
                running.approved_withheld |= runs == Some(false);
                continue;
            }
            let runs = match approved {
                None => Some(false),
                Some(_) => {
                    installation::installed_asks(locations, &entry.name, identifier, application)
                        .map(|asks| {
                            installed_build_may_run(approved, record, identifier, installed, &asks)
                        })
                }
            };
            if let Some(runs) = runs {
                *running.other.entry(installed.to_owned()).or_insert(true) &= runs;
            }
        }
        running
    }
}

/// An external repository's approval as a person reads it, what the commit
/// in question asks for, and the button that approves a commit or takes an
/// update. The approval line and the button are always there for an external
/// repository; what the commit asks for comes between them, with how an
/// update differs from what was approved right above the button. A row that
/// just moved or changed its meaning cannot be pressed at once, so a fetch
/// that brings an update never turns a press meant for something else into
/// an approval.
///
/// The approval line names every commit in full, so it can be compared with
/// what the person reviewed elsewhere; the button keeps the short form. When
/// installed apps are not the approved commit's, a row says whether they keep
/// running until it is built, and a commit offered that changed while the
/// page was open is pointed out. `networked` is every installed app with
/// network access that declares a message channel, which an app of the
/// commit shown may share one with.
#[allow(clippy::too_many_arguments)]
fn approval_rows(
    entry: &RepositoryEntry,
    known: Option<&RepositoryStatus>,
    approvals: Option<&Approvals>,
    programs_readable: bool,
    installed: Option<&Installation>,
    running: Option<&Running>,
    offer_changed: Option<&(String, String)>,
    networked: &[channel_peers::NetworkedApp],
) -> Vec<Row> {
    let name = &entry.name;
    let review = Review::of(entry, known, approvals, programs_readable);
    let approval = review.approval;
    let installed_before = running.is_some_and(|running| running.any);
    let text = match approval {
        _ if review.again() && review.record.is_some() => crate::service_locale::format(
            "repository.approval.programs",
            &[("commit", review.offered.unwrap_or_default())],
        ),
        _ if review.again() => crate::service_locale::format(
            "repository.approval.unrecorded",
            &[("commit", review.offered.unwrap_or_default())],
        ),
        Approval::Rewritten {
            expected, found, ..
        } => crate::service_locale::format(
            "repository.approval.rewritten",
            &[("expected", expected), ("found", found)],
        ),
        Approval::Waiting { newest: None } if installed_before => {
            crate::service_locale::text("repository.approval.unknown.installed").to_owned()
        }
        Approval::Waiting { newest: None } => {
            crate::service_locale::text("repository.approval.unknown").to_owned()
        }
        Approval::Waiting {
            newest: Some(newest),
        } => crate::service_locale::format(
            if installed_before {
                "repository.approval.waiting.installed"
            } else {
                "repository.approval.waiting"
            },
            &[("commit", newest)],
        ),
        Approval::UpdateAvailable { approved, newest } => crate::service_locale::format(
            "repository.approval.update",
            &[("approved", approved), ("newest", newest)],
        ),
        Approval::Applying { approved } => {
            crate::service_locale::format("repository.approval.applying", &[("commit", approved)])
        }
        Approval::Current { approved } => {
            crate::service_locale::format("repository.approval.current", &[("commit", approved)])
        }
    };
    let mut rows = vec![Row::text(&format!("approval:{name}"), text)];
    if let (Some(approved), Some(running)) = (approval.approved(), running) {
        for (commit, runs) in &running.other {
            rows.push(Row::text(
                &format!("installed:{name}:{commit}"),
                crate::service_locale::format(
                    if *runs {
                        "repository.installed.running"
                    } else {
                        "repository.installed.withheld"
                    },
                    &[("installed", commit), ("approved", approved)],
                ),
            ));
        }
        // The record is readable and of the approved commit, so the approved
        // build itself asks for more than it allows; the other cases have
        // rows of their own.
        let recorded = approvals
            .and_then(|approvals| approvals.repository(name))
            .is_some_and(|record| record.commit == approved);
        if running.approved_withheld && recorded {
            rows.push(Row::text(
                &format!("installed-exceeds:{name}"),
                crate::service_locale::format(
                    "repository.installed.exceeds",
                    &[("approved", approved)],
                ),
            ));
        }
    }
    if let Some((before, offered)) = offer_changed {
        rows.push(Row::text(
            &format!("offer-changed:{name}"),
            crate::service_locale::format(
                "repository.approval.offer_changed",
                &[("old", before), ("new", offered)],
            ),
        ));
    }
    let origin = format!("profile:{name}");
    if !review.readable {
        // The page-wide row says why; nothing is offered meanwhile.
    } else if let Some(offered) = review.offered.filter(|_| !review.rewritten) {
        let commit = short_commit(offered);
        match review.candidate {
            None => rows.push(Row::text(
                &origin,
                crate::service_locale::format(
                    "repository.profile.inspecting",
                    &[("commit", &commit)],
                ),
            )),
            Some(candidate) => {
                profile::profile_rows(
                    &mut rows,
                    &origin,
                    crate::service_locale::format(
                        "repository.profile.offered",
                        &[("commit", &commit)],
                    ),
                    &Shown::of_profile(&candidate.profile),
                    name.as_str(),
                    networked,
                );
                if candidate.profile.problems.is_empty()
                    && matches!(approval, Approval::UpdateAvailable { .. })
                {
                    profile::diff_rows(
                        &mut rows,
                        &format!("diff:{name}"),
                        review.record,
                        review.programs_readable,
                        &candidate.profile,
                    );
                }
            }
        }
    } else if let Approval::Current { approved } | Approval::Applying { approved } = approval {
        // What the approved commit asks for: as the Mutator read it, which
        // names every app by its title, or else as the record keeps it.
        let known = known.filter(|known| known.url == entry.url);
        let intro = crate::service_locale::format(
            "repository.profile.approved",
            &[("commit", &short_commit(approved))],
        );
        let record = review.record.filter(|record| record.commit == approved);
        if let Some(candidate) = known
            .and_then(|known| known.candidate_profile.as_ref())
            .filter(|candidate| candidate.commit == approved)
        {
            profile::profile_rows(
                &mut rows,
                &origin,
                intro,
                &Shown::of_profile(&candidate.profile),
                name.as_str(),
                networked,
            );
        } else if let Some(record) = record {
            let title = |id: &str| {
                installed
                    .and_then(|installed| installed.applications.get(id))
                    .map(|application| application.title.as_str())
            };
            profile::profile_rows(
                &mut rows,
                &origin,
                intro,
                &Shown::of_record(record, title),
                name.as_str(),
                networked,
            );
        }
    }
    let label = match (approval.approved(), review.offered) {
        (_, Some(commit)) if review.again() => crate::service_locale::format(
            "repository.approve.again",
            &[("commit", &short_commit(commit))],
        ),
        (None, Some(commit)) => crate::service_locale::format(
            "repository.approve.commit",
            &[("commit", &short_commit(commit))],
        ),
        (None, None) => crate::service_locale::text("repository.approve").to_owned(),
        (Some(_), Some(commit)) => crate::service_locale::format(
            "repository.update.commit",
            &[("commit", &short_commit(commit))],
        ),
        (Some(_), None) => crate::service_locale::text("repository.update").to_owned(),
    };
    let button = match review.approvable() {
        // The action says whether the page showed programs, so a press never
        // approves one the person was not shown.
        Some((commit, candidate)) => Row::button(format!("approve:{name}"), label, true)
            .with_action(approve_action(name, commit, &candidate.profile)),
        None => Row::button(format!("approve:{name}"), label, false),
    };
    rows.push(button);
    rows
}

fn approve_action(
    name: &RepositoryName,
    commit: &str,
    profile: &seeddesk_asset_repositories::RepositoryRiskProfile,
) -> String {
    let verb = if profile.theme_modules.is_empty() {
        "approve"
    } else {
        APPROVE_WITH_PROGRAMS
    };
    format!("{verb}:{name}:{commit}")
}

/// The verb of an approval pressed on a page that showed the programs the
/// commit's themes bring.
const APPROVE_WITH_PROGRAMS: &str = "approve-programs";

fn trust_rows(entry: &RepositoryEntry) -> [Row; 2] {
    let name = &entry.name;
    [
        Row::choice(
            format!("trust:{name}:external"),
            crate::service_locale::text("repository.trust.external"),
            entry.trust.is_external(),
            true,
        ),
        Row::choice(
            format!("trust:{name}:co_dev"),
            crate::service_locale::text("repository.trust.co_dev"),
            entry.trust.is_co_dev(),
            true,
        ),
    ]
}

impl AssetRepositories {
    fn choices<'a>(&'a self, grants: &'a approvals::ThemeGrants) -> permissions::Choices<'a> {
        permissions::Choices {
            grants,
            themes: &self.themes,
            configuration: self.configuration.as_ref().ok(),
            approvals: self.approvals.as_ref().ok(),
        }
    }

    fn pages(&self) -> (bool, Vec<ListPage>) {
        let mut groups = Vec::new();
        let can_add = match (&self.locations, &self.configuration) {
            (None, _) => {
                groups.push(vec![Row::text(
                    "no-home",
                    crate::service_locale::text("SeedDesk cannot find your home folder, so there is no list of repositories to show or change."),
                )]);
                false
            }
            (Some(_), _) if !self.loaded => {
                groups.push(vec![Row::text(
                    "loading",
                    crate::service_locale::text("Reading the list of repositories…"),
                )]);
                false
            }
            (Some(locations), Err(error)) => {
                let mut rows = vec![Row::text(
                    "unreadable",
                    crate::service_locale::text("repository.configuration.unreadable"),
                )];
                raw_rows(&mut rows, "unreadable", error);
                raw_rows(
                    &mut rows,
                    "unreadable:path",
                    &locations.configuration().display().to_string(),
                );
                groups.push(rows);
                false
            }
            (Some(locations), Ok(configuration)) => {
                if configuration.repositories.is_empty() {
                    groups.push(vec![Row::text(
                        "none",
                        crate::service_locale::text("No repositories yet."),
                    )]);
                } else if let Err(error) = &self.status {
                    let mut rows = vec![Row::text(
                        "status-unreadable",
                        crate::service_locale::text("repository.status.unreadable"),
                    )];
                    raw_rows(&mut rows, "status-unreadable", error);
                    groups.push(rows);
                }
                if let Err(error) = &self.approvals {
                    if configuration
                        .repositories
                        .iter()
                        .any(|entry| entry.trust.is_external())
                    {
                        let mut rows = vec![Row::text(
                            "approvals-unreadable",
                            crate::service_locale::text("repository.approvals.unreadable"),
                        )];
                        raw_rows(&mut rows, "approvals-unreadable", error);
                        raw_rows(
                            &mut rows,
                            "approvals-unreadable:path",
                            &locations.approvals().display().to_string(),
                        );
                        groups.push(rows);
                    }
                }
                if let Some(error) = &self.programs_unreadable {
                    if configuration
                        .repositories
                        .iter()
                        .any(|entry| entry.trust.is_external())
                    {
                        let mut rows = vec![Row::text(
                            "programs-unreadable",
                            crate::service_locale::text("repository.programs.unreadable"),
                        )];
                        raw_rows(&mut rows, "programs-unreadable", error);
                        raw_rows(
                            &mut rows,
                            "programs-unreadable:path",
                            &locations.theme_modules().display().to_string(),
                        );
                        groups.push(rows);
                    }
                }
                for entry in &configuration.repositories {
                    let name = &entry.name;
                    let mut rows = vec![Row::heading(&format!("repository:{name}"), name.as_str())];
                    rows.extend(description_rows(
                        entry,
                        self.known(name),
                        self.installations.get(name),
                    ));
                    // The choices come before what depends on them, so
                    // switching adds or takes away rows only below them.
                    rows.extend(trust_rows(entry));
                    // Making it external approves what it has checked out,
                    // but no program: the person is shown none here.
                    if entry.trust.is_co_dev()
                        && self.themes.themes.iter().any(|theme| {
                            theme.repository.as_deref() == Some(name.as_str())
                                && theme
                                    .theme
                                    .bundle
                                    .as_ref()
                                    .is_some_and(|bundle| bundle.wasm.is_some())
                        })
                    {
                        rows.push(Row::text(
                            &format!("trust-programs:{name}"),
                            crate::service_locale::text("repository.trust.programs"),
                        ));
                    }
                    if entry.trust.is_external() {
                        rows.extend(approval_rows(
                            entry,
                            self.known(name),
                            self.approvals.as_ref().ok(),
                            self.programs_unreadable.is_none(),
                            self.installations.get(name),
                            self.running.get(name),
                            self.offer_changed.get(name),
                            &self.networked,
                        ));
                    }
                    let themes: Vec<&str> = self
                        .themes
                        .themes
                        .iter()
                        .filter(|theme| theme.repository.as_deref() == Some(name.as_str()))
                        .map(|theme| theme.theme.label.as_str())
                        .collect();
                    if !themes.is_empty() {
                        let origin = format!("themes:{name}");
                        rows.push(Row::text(
                            &origin,
                            crate::service_locale::text("repository.themes.guidance"),
                        ));
                        raw_rows(&mut rows, &origin, &themes.join(", "));
                    }
                    if let Some(question) = self
                        .removal_question
                        .as_ref()
                        .filter(|question| &question.name == name)
                    {
                        let commits = question.work.commits;
                        let count = seeddesk_app_services::regional::integer(commits);
                        rows.push(Row::text(
                            &format!("remove-question:{name}"),
                            crate::service_locale::plural(
                                "repository.remove.local_work",
                                commits,
                                &[("count", &count)],
                            ),
                        ));
                        rows.push(Row::button(
                            format!("remove-confirm:{name}"),
                            crate::service_locale::plural(
                                "repository.remove.local_work.confirm",
                                commits,
                                &[("count", &count)],
                            ),
                            true,
                        ));
                        rows.push(Row::button(
                            format!("remove-cancel:{name}"),
                            crate::service_locale::text("Cancel"),
                            true,
                        ));
                    } else {
                        rows.push(Row::button(
                            format!("remove:{name}"),
                            crate::service_locale::format(
                                "Remove {name}",
                                &[("name", name.as_ref())],
                            ),
                            true,
                        ));
                    }
                    groups.push(rows);
                }
                let kept = &self.removing;
                for (name, removing) in kept.iter().take(MAX_KEPT_ROWS) {
                    groups.push(removing_rows(name, removing));
                }
                if kept.len() > MAX_KEPT_ROWS {
                    groups.push(vec![Row::text(
                        "kept-more",
                        crate::service_locale::plural(
                            "repository.kept.count",
                            (kept.len() - MAX_KEPT_ROWS) as u64,
                            &[(
                                "count",
                                &seeddesk_app_services::regional::integer(
                                    kept.len() - MAX_KEPT_ROWS,
                                ),
                            )],
                        ),
                    )]);
                }
                true
            }
        };
        let mut pinned = Vec::new();
        let mut choices = Vec::new();
        if self.loaded && self.locations.is_some() {
            match &self.theme_grants {
                Ok(grants) => {
                    let review = self.theme_review.lock().clone();
                    (pinned, choices) = self.choices(grants).groups(review.as_deref());
                }
                Err(error) => {
                    let mut rows = vec![Row::text(
                        "permissions-unreadable",
                        crate::service_locale::text("repository.permissions.unreadable"),
                    )];
                    raw_rows(&mut rows, "permissions-unreadable", error);
                    choices.push(rows);
                }
            }
        }
        if let Some(error) = self.catalogue.as_ref().and_then(CatalogueCache::error) {
            let mut rows = vec![Row::text(
                "themes-unreadable",
                crate::service_locale::text("repository.themes.failed"),
            )];
            raw_rows(&mut rows, "themes-unreadable", error);
            groups.push(rows);
        }
        if let Some(notice) = &self.notice {
            for (index, detail) in notice.raw_details().iter().enumerate() {
                let origin = format!("notice-detail:{index}");
                let mut rows = vec![Row::text(
                    &origin,
                    crate::service_locale::text("repository.change.detail"),
                )];
                raw_rows(&mut rows, &origin, detail);
                groups.push(rows);
            }
        }
        (can_add, paginate(groups, choices, &pinned))
    }
}

impl Model for AssetRepositories {
    fn view(&self) -> View {
        let (can_add, pages) = self.pages();
        let total = pages.len();
        let current = self.page.min(total - 1);
        let mut rows = vec![
            Row::text("about", crate::service_locale::text("repository.assets.about")),
            Row::text(
                "keeping",
                crate::service_locale::text("SeedDesk keeps a clone of each one while the Mutator is open, and fetches it every few minutes."),
            ),
        ];
        let page = pages.into_iter().nth(current).unwrap_or_default();
        rows.extend(page.repositories);
        if total > 1 {
            rows.push(Row::text(
                "repositories:range",
                crate::service_locale::format(
                    "repository.page.range",
                    &[
                        (
                            "page",
                            &seeddesk_app_services::regional::integer(current + 1),
                        ),
                        ("pages", &seeddesk_app_services::regional::integer(total)),
                    ],
                ),
            ));
            rows.push(
                Row::button(
                    "repositories:previous",
                    crate::service_locale::text("repository.page.previous"),
                    current > 0,
                )
                .with_action(format!("repositories:page:{}", current.saturating_sub(1))),
            );
            rows.push(
                Row::button(
                    "repositories:next",
                    crate::service_locale::text("repository.page.next"),
                    current + 1 < total,
                )
                .with_action(format!(
                    "repositories:page:{}",
                    (current + 1).min(total - 1)
                )),
            );
        }
        rows.push(Row::heading(
            "add-heading",
            crate::service_locale::text("Add a repository"),
        ));
        rows.push(Row::field(
            &self.url_field(),
            crate::service_locale::text("Address of the Git repository"),
            "",
        ));
        rows.push(Row::field(
            &self.branch_field(),
            crate::service_locale::text(
                "Branch to use, or nothing for the repository's default branch",
            ),
            "",
        ));
        rows.push(Row::choice(
            "add-trust:external",
            crate::service_locale::text("repository.trust.external"),
            self.add_trust.is_external(),
            true,
        ));
        rows.push(Row::choice(
            "add-trust:co_dev",
            crate::service_locale::text("repository.trust.co_dev"),
            self.add_trust.is_co_dev(),
            true,
        ));
        rows.push(Row::text(
            "add-trust:about",
            crate::service_locale::text(match self.add_trust {
                RepositoryTrust::External => "repository.add.external.about",
                RepositoryTrust::CoDev => "repository.add.co_dev.about",
            }),
        ));
        rows.push(Row::text(
            "add-trust:programs",
            crate::service_locale::text(match self.add_trust {
                RepositoryTrust::External => "repository.add.external.theme_access",
                RepositoryTrust::CoDev => "repository.add.co_dev.theme_access",
            }),
        ));
        if let Some(earlier) = &self.earlier_data {
            rows.push(Row::heading(
                "add-earlier-data",
                crate::service_locale::text("repository.add.earlier_data.heading"),
            ));
            rows.push(Row::text(
                "add-earlier-data:about",
                crate::service_locale::format(
                    "repository.add.earlier_data.about",
                    &[("name", earlier.name.as_str())],
                ),
            ));
            rows.push(Row::button(
                "add-earlier-data:add",
                crate::service_locale::text("repository.add.earlier_data.add"),
                can_add,
            ));
            rows.push(Row::button(
                "add-earlier-data:cancel",
                crate::service_locale::text("Cancel"),
                true,
            ));
        } else {
            rows.push(Row::button(
                "add",
                crate::service_locale::text("Add repository"),
                can_add,
            ));
        }
        rows.extend(page.permissions);
        View {
            title: crate::service_locale::text("repository.assets.title").into(),
            rows,
            notice: self.notice.as_ref().map(|notice| {
                notice.heading_for_language(seeddesk_app_services::regional::preferences().language)
            }),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, fields } = action else {
            return;
        };
        // A warning before an add answers only its own two buttons; anything
        // else the person does sets it aside, and Add asks again.
        let earlier_data = self.earlier_data.take();
        if id == "add-earlier-data:cancel" {
            return;
        }
        // So does the question before a removal that deletes commits.
        let removal_question = self.removal_question.take();
        if id.starts_with("remove-cancel:") {
            return;
        }
        if let Some(target) = id.strip_prefix("repositories:page:") {
            if let Ok(target) = target.parse::<usize>() {
                if target < self.pages().1.len() {
                    self.page = target;
                }
            }
            return;
        }
        // The kind of the next repository is the form's own until Add.
        if let Some(trust) = id.strip_prefix("add-trust:").and_then(trust_named) {
            self.add_trust = trust;
            return;
        }
        let Some(locations) = self.locations.clone().filter(|_| self.loaded) else {
            return;
        };
        if id.starts_with(permissions::ACTION) {
            let Ok(grants) = &self.theme_grants else {
                return;
            };
            if !self
                .view()
                .rows
                .iter()
                .any(|row| row.enabled && row.action_id.as_deref() == Some(id.as_str()))
            {
                return;
            }
            let Some(change) = self.choices(grants).change(&id) else {
                return;
            };
            self.notice =
                permissions::save(&locations, self.catalogue.as_mut(), grants, change).err();
        } else if id == "add" {
            let url = fields.get(&self.url_field()).map_or("", String::as_str);
            let branch = fields.get(&self.branch_field()).map(String::as_str);
            self.add(&locations, url, branch, self.add_trust, None);
        } else if id == "add-earlier-data:add" {
            if let Some(earlier) = earlier_data {
                self.add(
                    &locations,
                    &earlier.url,
                    earlier.branch.as_deref(),
                    earlier.trust,
                    Some(&earlier.name),
                );
            }
        } else if let Some(name) = id
            .strip_prefix("remove:")
            .and_then(|name| RepositoryName::parse(name).ok())
        {
            // Commits only the clone holds are deleted with it, so the person
            // is asked first, told how many.
            match local_work::measure(&locations, &locations.clone_directory(&name), &[]) {
                Ok(work) if work.commits > 0 => {
                    self.notice = None;
                    self.removal_question = Some(RemovalQuestion { name, work });
                }
                Ok(_) => self.remove(&locations, &name, &[]),
                Err(error) => {
                    self.notice = Some(crate::service_locale::with_detail(
                        "repository.remove.local_work.unchecked",
                        shown(error.to_string()),
                    ));
                }
            }
        } else if let Some(name) = id
            .strip_prefix("remove-confirm:")
            .and_then(|name| RepositoryName::parse(name).ok())
        {
            // Exactly what the question showed is confirmed.
            if let Some(question) = removal_question.filter(|question| question.name == name) {
                self.remove(&locations, &name, &question.work.tips);
            }
        } else if let Some(name) = id
            .strip_prefix("remove-kept:")
            .and_then(|name| RepositoryName::parse(name).ok())
        {
            // Exactly what the page showed is confirmed: commits found since
            // keep the clone, and the page asks again.
            if let Some(refused) = self
                .removing
                .get(&name)
                .and_then(|removing| removing.refused.clone())
            {
                match local_work::confirm(&locations, &name, &refused.tips) {
                    Ok(()) => {
                        self.notice = None;
                        finish_removal(&locations, &*self.layer, &name);
                    }
                    Err(error) => {
                        self.notice = Some(crate::service_locale::with_detail(
                            "repository.change.unsaved",
                            shown(error.to_string()),
                        ));
                    }
                }
            }
        } else if let Some((name, trust)) = id
            .strip_prefix("trust:")
            .and_then(|rest| rest.rsplit_once(':'))
            .and_then(|(name, trust)| {
                Some((RepositoryName::parse(name).ok()?, trust_named(trust)?))
            })
        {
            self.notice = self.set_trust(&locations, &name, trust);
        } else if let Some((verb, name, commit)) = id.split_once(':').and_then(|(verb, rest)| {
            let (name, commit) = rest.rsplit_once(':')?;
            Some((verb, RepositoryName::parse(name).ok()?, commit))
        }) {
            if matches!(verb, "approve" | APPROVE_WITH_PROGRAMS) {
                self.notice =
                    Self::approve(&locations, &name, commit, verb == APPROVE_WITH_PROGRAMS);
            }
        }
        self.read();
    }

    fn refresh(&mut self) {
        self.read();
    }

    /// Everything this page shows is kept in files the Mutator, the desktop
    /// and this page replace as they change: the list and the choices made
    /// about it, what became of each repository, and what is installed.
    fn followed(&self) -> Vec<PathBuf> {
        let Some(locations) = &self.locations else {
            return Vec::new();
        };
        let mut files = vec![
            locations.configuration().to_owned(),
            locations.credentials(),
            locations.approvals(),
            locations.theme_modules(),
            locations.theme_sight(),
            locations.theme_permissions(),
            locations.status_file(),
            theme_installation::record_path(locations),
            repository::catalogue_path(locations.home()),
            repository::preview_path(locations.home()),
        ];
        let listed = self
            .configuration
            .iter()
            .flat_map(|configuration| &configuration.repositories)
            .map(|entry| &entry.name);
        for name in listed.chain(self.removing.keys()) {
            files.push(installation::record_path(locations, name));
            files.push(locations.removal_record(name));
        }
        files
    }
}

fn trust_named(name: &str) -> Option<RepositoryTrust> {
    match name {
        "external" => Some(RepositoryTrust::External),
        "co_dev" => Some(RepositoryTrust::CoDev),
        _ => None,
    }
}

impl AssetRepositories {
    fn remove(&mut self, locations: &Locations, name: &RepositoryName, confirmed: &[String]) {
        if !confirmed.is_empty() {
            if let Err(error) = local_work::confirm(locations, name, confirmed) {
                self.notice = Some(crate::service_locale::with_detail(
                    "repository.change.unsaved",
                    shown(error.to_string()),
                ));
                return;
            }
        }
        match configuration::remove(locations, name) {
            Ok(removed) => {
                self.notice = None;
                if removed {
                    finish_removal(locations, &*self.layer, name);
                }
            }
            Err(error) => self.notice = Some(change_error(error, "", None)),
        }
    }

    /// Adds `url`, first uninstalling any leftover record from an earlier repo of the same name
    /// (aborting with notice and keeping the URL field if uninstall fails), and pausing for
    /// confirmation if earlier app data exists.
    fn add(
        &mut self,
        locations: &Locations,
        url: &str,
        branch: Option<&str>,
        trust: RepositoryTrust,
        accepted: Option<&RepositoryName>,
    ) {
        let mut answer =
            configuration::add_unless_earlier_data(locations, url, branch, trust, accepted);
        if let Err(configuration::ChangeError::EarlierInstallation {
            name,
            unreadable: None,
            ..
        }) = &answer
        {
            let name = name.clone();
            // Asked again once, after the cleanup, so the earlier-data
            // question still comes after it; a second refusal is shown as
            // busy.
            match installation::uninstall_removed(locations, &*self.layer, &name) {
                Ok(_) | Err(installation::NotUninstalled::Listed) => {
                    answer = configuration::add_unless_earlier_data(
                        locations, url, branch, trust, accepted,
                    );
                }
                Err(installation::NotUninstalled::Busy) => {
                    self.notice = Some(earlier_installation_busy(&name));
                    return;
                }
                Err(installation::NotUninstalled::Failed(detail)) => {
                    self.notice = Some(
                        crate::service_locale::deferred(
                            "repository.add.earlier_installation.failed",
                            &[("name", name.as_str())],
                        )
                        .with_raw_detail(shown(detail)),
                    );
                    return;
                }
                Err(installation::NotUninstalled::Unreadable(error)) => {
                    self.notice = Some(earlier_installation_unreadable(
                        &name,
                        &locations.installation_directory(&name),
                        error.to_string(),
                    ));
                    return;
                }
            }
        }
        match answer {
            Ok(configuration::Added::Entry(_)) => {
                self.notice = None;
                self.added += 1;
                self.add_trust = RepositoryTrust::External;
            }
            Ok(configuration::Added::EarlierData(name)) => {
                self.notice = None;
                self.earlier_data = Some(EarlierData {
                    url: url.to_owned(),
                    branch: branch.map(str::to_owned),
                    trust,
                    name,
                });
            }
            Err(error) => self.notice = Some(change_error(error, url, branch)),
        }
    }

    fn entry(&self, name: &RepositoryName) -> Option<&RepositoryEntry> {
        self.configuration.as_ref().ok()?.repository(name)
    }

    /// Sets `name`'s trust: switching to External keeps the checked-out commit approved only if
    /// cleanly inspected (never approving without a recorded capability profile); switching to
    /// CoDev drops approval.
    fn set_trust(
        &self,
        locations: &Locations,
        name: &RepositoryName,
        trust: RepositoryTrust,
    ) -> Option<crate::service_locale::DeferredText> {
        let entry = self.entry(name)?;
        if entry.trust == trust {
            return None;
        }
        let changed = match trust {
            RepositoryTrust::CoDev => {
                configuration::set_trust(locations, name, RepositoryTrust::CoDev, None)
            }
            RepositoryTrust::External => {
                let status = read_status(locations).ok();
                let known = status
                    .as_ref()
                    .and_then(|status| status.repositories.get(name))
                    .filter(|known| known.url == entry.url && known.history_rewritten.is_none());
                let candidate = known.and_then(|known| {
                    let head = known
                        .head
                        .as_deref()
                        .filter(|head| configuration::is_valid_commit(head))?;
                    known.candidate_profile.as_ref().filter(|candidate| {
                        candidate.commit == head && candidate.profile.problems.is_empty()
                    })
                });
                configuration::set_trust_with_profile(
                    locations,
                    name,
                    RepositoryTrust::External,
                    candidate.map(|candidate| candidate.commit.as_str()),
                    candidate.map(|candidate| &candidate.profile),
                    now_unix_ms(),
                )
            }
        };
        changed.err().map(|error| change_error(error, "", None))
    }

    /// Approves `commit` for `name` only if disk state (list, status, approvals) still offers and
    /// permits it; `programs` records whether the UI page showed theme programs.
    fn approve(
        locations: &Locations,
        name: &RepositoryName,
        commit: &str,
        programs: bool,
    ) -> Option<crate::service_locale::DeferredText> {
        let changed = || {
            Some(crate::service_locale::deferred(
                "repository.approve.changed",
                &[],
            ))
        };
        let read = read_snapshot(locations);
        let configuration = match read.configuration {
            Ok(configuration) => configuration,
            Err(error) => {
                return Some(crate::service_locale::with_detail(
                    "repository.change.unreadable",
                    error,
                ))
            }
        };
        let entry = configuration.repository(name)?;
        if !entry.trust.is_external() {
            return changed();
        }
        let approvals = match read.approvals {
            Ok(approvals) => approvals,
            Err(error) => {
                return Some(crate::service_locale::with_detail(
                    "repository.approve.unreadable",
                    error,
                ))
            }
        };
        if let Some(error) = read.programs_unreadable.as_ref().filter(|_| programs) {
            return Some(crate::service_locale::with_detail(
                "repository.approve.programs.unreadable",
                error.clone(),
            ));
        }
        let status = read_status(locations).ok();
        let known = status
            .as_ref()
            .and_then(|status| status.repositories.get(name));
        let programs_readable = read.programs_unreadable.is_none();
        let Some((offered, candidate)) =
            Review::of(entry, known, Some(&approvals), programs_readable).approvable()
        else {
            return changed();
        };
        if offered != commit || candidate.profile.theme_modules.is_empty() == programs {
            return changed();
        }
        // The approval must not copy a legacy screen grant to the new revision.
        configuration::approve_commit_with_profile(
            locations,
            name,
            commit,
            &candidate.profile,
            &Default::default(),
            now_unix_ms(),
        )
        .err()
        .map(|error| change_error(error, "", None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{keep_form, keep_rendered};
    use seeddesk_app_drawing::text::Text;
    use seeddesk_app_storage::test_support::Directory;
    use seeddesk_asset_repositories::approvals;
    use seeddesk_asset_repositories::fake_layer::{FakeApplication, FakeLayer};
    use seeddesk_control_ui::{form::App, paint};
    use seeddesk_settings_ui::test_support::form_helpers::{press_with, row};
    use std::collections::BTreeMap;

    /// A short stand-in for a GitHub sign-in token, built from parts so that no
    /// literal here reads as a real token to a secret scanner.
    const TOKEN: &str = concat!("gh", "p_", "secret0123456789");

    const APPS_URL: &str = "file:///srv/apps.git";

    fn page_at(locations: Option<Locations>) -> AssetRepositories {
        AssetRepositories::at(locations, Arc::new(FakeLayer::new(48)))
    }
    const STALE_APPROVAL: &str = "What this repository offers changed before your press, so nothing was approved. Look at it again.";

    fn commit(ch: char) -> String {
        ch.to_string().repeat(40)
    }

    #[test]
    fn raw_rows_name_hidden_characters_and_cut_between_them() {
        let mut rows = Vec::new();
        raw_rows(&mut rows, "x", "a\r\nb\rc\u{202E}d\te");
        let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(labels, ["a\nb\\u{d}c\\u{202e}d e"]);
        assert_eq!(rows[0].id, "x:detail:0");
        assert_eq!(rows[0].indent, 1);

        let mut rows = Vec::new();
        raw_rows(&mut rows, "x", &"\u{1}".repeat(1000));
        // A named character takes five bytes, which do not divide 4096: a cut
        // by bytes alone would split one.
        let labels: Vec<&str> = rows.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(labels, ["\\u{1}".repeat(819), "\\u{1}".repeat(181)]);
        assert_eq!(labels[0].len(), 4095);
        assert_eq!(rows[0].indent, 1);
        assert_eq!(rows[1].id, "x:detail:1");
        assert_eq!(rows[1].indent, 1);

        let mut rows = Vec::new();
        raw_line(&mut rows, "y", "a\nb");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "y:detail:0");
        assert_eq!(rows[0].label, "a\\u{a}b");
        assert_eq!(rows[0].indent, 1);

        let mut rows = Vec::new();
        raw_rows(&mut rows, "x", "");
        raw_line(&mut rows, "y", "");
        assert!(rows.is_empty());
    }

    fn cold_page() -> (Directory, Locations, AssetRepositories) {
        let home = Directory::new("asset-repositories");
        let locations = Locations::under_home(&home.path);
        let page = page_at(Some(locations.clone()));
        (home, locations, page)
    }

    fn page() -> (Directory, Locations, AssetRepositories) {
        let (home, locations, mut page) = cold_page();
        page.refresh();
        (home, locations, page)
    }

    #[track_caller]
    fn apps_repo() -> (Directory, Locations, AssetRepositories) {
        let (home, locations, page) = page();
        configuration::add(&locations, APPS_URL, None).unwrap();
        (home, locations, page)
    }

    #[track_caller]
    fn label<'a>(view: &'a View, id: &str) -> &'a str {
        &row(view, id)
            .unwrap_or_else(|| panic!("missing row {id}"))
            .label
    }

    fn press(page: &mut AssetRepositories, id: &str, fields: &[(&str, &str)]) {
        press_with(page, id, fields);
    }

    #[test]
    fn package_permissions_are_separate_and_a_stale_press_cannot_restore_them() {
        use seeddesk_asset_repositories::capabilities::ThemePermission::{ReadPointer, ReadScreen};
        let (_home, locations, mut page) = page();
        assert!(!page
            .view()
            .rows
            .iter()
            .any(|row| row.id.starts_with("builtin:")));
        configuration::add_with_trust(&locations, APPS_URL, None, RepositoryTrust::CoDev).unwrap();
        write_catalogue(&locations, vec![requesting_theme('1')]);
        page.refresh();
        let mut other = page_at(Some(locations.clone()));
        let action = |page: &AssetRepositories, id: &str| {
            row(&page.view(), id).unwrap().action_id.clone().unwrap()
        };
        let view = page.view();
        let key = &view
            .rows
            .iter()
            .find(|row| row.id.ends_with(":pending"))
            .unwrap()
            .id;
        let base = key.strip_suffix(":pending").unwrap();
        assert!(base.starts_with("package:"));
        let pointer = &format!("{base}:ReadPointer");
        let screen = &format!("{base}:ReadScreen");
        let deny = action(&page, &format!("{base}:deny"));
        press(&mut page, &deny, &[]);
        assert!(row(&page.view(), key).is_none());
        assert!(row(&page.view(), pointer).unwrap().personal);
        let old_pointer = action(&page, pointer);
        let old_screen = action(&page, screen);
        press(&mut page, &old_pointer, &[]);
        press(&mut page, &old_screen, &[]);
        let read = || approvals::theme_permissions::read_under_home(locations.home()).unwrap();
        let request = read().decisions()[0].request.clone();
        assert!(read().allows(&request, ReadPointer));
        assert!(!read().allows(&request, ReadScreen));
        other.refresh();
        let stale = action(&other, screen);
        let allow = action(&page, screen);
        press(&mut page, &allow, &[]);
        assert!(read().allows(&request, ReadScreen));
        assert!(!row(&page.view(), pointer).unwrap().personal);
        let revoke = action(&page, pointer);
        press(&mut page, &revoke, &[]);
        assert!(!read().allows(&request, ReadPointer));
        assert!(read().allows(&request, ReadScreen));
        press(&mut other, &stale, &[]);
        assert!(other.notice.is_some());
        assert!(!read().allows(&request, ReadPointer));
        assert!(read().allows(&request, ReadScreen));
        let revoke = action(&page, screen);
        press(&mut page, &revoke, &[]);
        press(&mut page, &old_pointer, &[]);
        assert!(read().decision(&request).unwrap().0.is_empty());
        assert!(row(&page.view(), key).is_none());
        let allow = action(&page, pointer);
        press(&mut page, &allow, &[]);
        let withdraw = action(&page, &format!("{base}:deny"));
        press(&mut page, &withdraw, &[]);
        assert!(read().decision(&request).unwrap().0.is_empty());
        seeddesk_atomic_file::write(locations.theme_permissions(), "malformed").unwrap();
        page.refresh();
        assert!(row(&page.view(), "permissions-unreadable").is_some());
        assert!(row(&page.view(), pointer).is_none());
        draw(page);
    }

    fn set_status(locations: &Locations, name: &str, known: RepositoryStatus) {
        status::update(locations, |status| {
            status
                .repositories
                .insert(RepositoryName::parse(name).unwrap(), known);
        })
        .unwrap();
    }

    fn set_offered(
        locations: &Locations,
        page: &mut AssetRepositories,
        head: &str,
        upstream: &str,
        profile: seeddesk_asset_repositories::RepositoryRiskProfile,
    ) {
        set_status(
            locations,
            "apps",
            inspected(ready(APPS_URL, head, upstream), upstream, profile),
        );
        page.refresh();
    }

    #[track_caller]
    fn write_catalogue(
        locations: &Locations,
        themes: Vec<seeddesk_ui::appearance::theme::repository::RepositoryTheme>,
    ) -> std::path::PathBuf {
        use seeddesk_ui::appearance::theme::repository::{
            self, RepositoryThemes, CATALOGUE_SCHEMA,
        };
        let path = repository::catalogue_path(locations.home());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let catalogue = RepositoryThemes {
            schema: CATALOGUE_SCHEMA,
            themes,
        };
        seeddesk_atomic_file::write(&path, catalogue.to_bytes().unwrap()).unwrap();
        path
    }

    fn repo_theme(
        repository: &str,
        id: &str,
        label: &str,
        commit: &str,
    ) -> seeddesk_ui::appearance::theme::repository::RepositoryTheme {
        let mut theme = seeddesk_ui::appearance::theme::Theme::original();
        theme.name = id.into();
        theme.label = label.into();
        seeddesk_ui::appearance::theme::repository::RepositoryTheme {
            request: None,
            repository: repository.into(),
            id: id.into(),
            commit: commit.into(),
            theme,
        }
    }

    fn requesting_theme(
        digest: char,
    ) -> seeddesk_ui::appearance::theme::repository::RepositoryTheme {
        let mut theme = repo_theme("apps", "paper", "Misleading approval label", &commit('a'));
        theme.request = Some(
            seeddesk_ui::appearance::theme::repository::RequestedAccess {
                source_sha256: digest.to_string().repeat(64),
                read_pointer: true,
                read_screen: true,
                run_module: true,
                draw_overlay: false,
                react_to_windows: false,
                deform_windows: false,
                link_controls: false,
            },
        );
        theme
    }

    // Removing the pending row can move a group to the preceding page. Follow the form's
    // controls so a press always comes from the page that actually offers it.
    #[track_caller]
    fn permission_view(page: &mut AssetRepositories, prefix: &str) -> Option<View> {
        let last = page.pages().1.len() - 1;
        let current = page.page.min(last);
        let mut view = page.view();
        for index in (0..current).rev() {
            let previous = row(&view, "repositories:previous").unwrap();
            assert!(previous.enabled);
            press(page, previous.action_id.as_deref().unwrap(), &[]);
            assert_eq!(page.page, index);
            view = page.view();
        }
        for index in 0..=last {
            if view.rows.iter().any(|row| row.id.starts_with(prefix)) {
                return Some(view);
            }
            if index < last {
                let next = row(&view, "repositories:next").unwrap();
                assert!(next.enabled);
                press(page, next.action_id.as_deref().unwrap(), &[]);
                assert_eq!(page.page, index + 1);
                view = page.view();
            }
        }
        None
    }

    #[track_caller]
    fn package_action(page: &mut AssetRepositories, suffix: &str) -> String {
        permission_view(page, "package:")
            .expect("missing package permissions")
            .rows
            .into_iter()
            .find(|row| row.id.starts_with("package:") && row.id.ends_with(suffix) && row.enabled)
            .unwrap_or_else(|| panic!("missing enabled package action {suffix}"))
            .action_id
            .unwrap()
    }

    #[test]
    fn desktop_simulation_permissions_can_be_withdrawn_individually() {
        use seeddesk_asset_repositories::capabilities::ThemePermission::{
            DeformWindows, LinkControls, ReactToWindows, ReadPointer, ReadScreen,
        };
        let (_home, locations, mut page) = page();
        configuration::add_with_trust(&locations, APPS_URL, None, RepositoryTrust::CoDev).unwrap();
        for theme in ["sailcloth", "escapement", "night-freight", "tidepool"] {
            page.theme_review
                .update(|review| *review = Some(theme.to_owned()));
            page.refresh();
            let view = page.view();
            assert!(!view
                .rows
                .iter()
                .any(|row| row.id.starts_with("builtin:") || row.id.starts_with("package:")));
        }
        let mut theme = requesting_theme('1');
        let request = theme.request.as_mut().unwrap();
        request.react_to_windows = true;
        request.deform_windows = true;
        request.link_controls = true;
        write_catalogue(&locations, vec![theme]);
        page.theme_review
            .update(|review| *review = Some("repository:apps:paper".to_owned()));
        page.refresh();
        let view = page.view();
        assert!(view.rows[2].id.starts_with("package:"));
        assert!(view.rows[3].id.ends_with(":pending"));
        assert_eq!(
            view.rows
                .iter()
                .filter(|row| row.id == view.rows[2].id)
                .count(),
            1
        );
        let read = || approvals::theme_permissions::read_under_home(locations.home()).unwrap();
        assert!(read().decisions().is_empty());
        for key in [
            ":ReactToWindows",
            ":DeformWindows",
            ":LinkControls",
            ":DeformWindows",
        ] {
            let action = package_action(&mut page, key);
            press(&mut page, &action, &[]);
            assert!(page.notice.is_none());
        }
        let saved = read();
        let request = &saved.decisions()[0].request;
        assert!(saved.allows(request, ReactToWindows));
        assert!(saved.allows(request, LinkControls));
        for other in [DeformWindows, ReadPointer, ReadScreen] {
            assert!(!saved.allows(request, other));
        }
    }

    #[test]
    fn package_permissions_follow_the_external_approval_and_source_digest() {
        use seeddesk_asset_repositories::capabilities::ThemePermission::{ReadPointer, ReadScreen};
        use seeddesk_locale::Language;
        let (_home, locations, mut page) = apps_repo();
        let name = RepositoryName::parse("apps").unwrap();
        let approve = |when| {
            let profile = seeddesk_asset_repositories::RepositoryRiskProfile {
                themes: vec!["paper".into()],
                ..Default::default()
            };
            assert!(configuration::approve_commit_with_profile(
                &locations,
                &name,
                &commit('a'),
                &profile,
                &Default::default(),
                when,
            )
            .unwrap());
        };
        write_catalogue(&locations, vec![requesting_theme('1')]);
        page.refresh();
        assert!(permission_view(&mut page, "package:").is_none());
        approve(4);
        page.refresh();
        let action = package_action(&mut page, ":ReadPointer");
        for language in [Language::English, Language::German] {
            crate::service_locale::in_language(language, || {
                let view = page.view();
                let rows = view
                    .rows
                    .iter()
                    .filter(|row| row.id.starts_with("package:"))
                    .collect::<Vec<_>>();
                assert!(
                    rows[0].label.contains("apps/paper") && rows[0].label.contains("aaaaaaaaaa")
                );
                assert!(rows
                    .iter()
                    .all(|row| !row.label.contains("Misleading approval label")));
                assert!(rows
                    .iter()
                    .any(|row| row.id.ends_with(":RunModule") && !row.enabled));
                assert!(rows.iter().all(|row| !row.id.ends_with(":DrawOverlay")));
                assert_eq!(package_action(&mut page, ":ReadPointer"), action);
            });
        }
        let read = || approvals::theme_permissions::read_under_home(locations.home()).unwrap();
        // Identical commit, new repository approval while the page is open.
        approve(5);
        press(&mut page, &action, &[]);
        assert!(page.notice.is_some());
        assert!(read().decisions().is_empty());
        let action = package_action(&mut page, ":ReadPointer");
        write_catalogue(&locations, vec![requesting_theme('2')]);
        press(&mut page, &action, &[]);
        assert!(page.notice.is_some());
        assert!(read().decisions().is_empty());
        let action = package_action(&mut page, ":ReadPointer");
        press(&mut page, &action, &[]);
        assert!(page.notice.is_none());
        let request = read().decisions()[0].request.clone();
        assert!(read().allows(&request, ReadPointer));
        assert!(!read().allows(&request, ReadScreen));
        let screen = package_action(&mut page, ":ReadScreen");
        let path = write_catalogue(&locations, vec![requesting_theme('2')]);
        seeddesk_atomic_file::write(&path, b"damaged").unwrap();
        press(&mut page, &screen, &[]);
        assert!(page.notice.is_some());
        assert!(!read().allows(&request, ReadScreen));
        assert!(permission_view(&mut page, "package:").is_none());
        let view = permission_view(&mut page, "inactive:").unwrap();
        let withdraw = view
            .rows
            .iter()
            .find(|row| row.id.starts_with("inactive:") && row.id.ends_with(":withdraw"))
            .unwrap();
        press(&mut page, withdraw.action_id.as_deref().unwrap(), &[]);
        assert!(page.notice.is_none());
        assert!(!read().allows(&request, ReadPointer));
        draw(page);
    }

    #[test]
    fn package_permissions_are_separate_for_installed_and_previewed_versions() {
        use seeddesk_asset_repositories::{
            capabilities::ThemePermission::{ReadPointer, ReadScreen},
            lock::{self, LockPurpose, Wait},
        };
        use seeddesk_ui::appearance::theme::repository::{self, ThemePreview};
        let (_home, locations, mut page) = page();
        configuration::add_with_trust(&locations, APPS_URL, None, RepositoryTrust::CoDev).unwrap();
        write_catalogue(&locations, vec![requesting_theme('1')]);
        let path = repository::preview_path(locations.home());
        let preview = |owner: char| {
            let delta = ThemePreview {
                schema: repository::CATALOGUE_SCHEMA,
                owner: owner.to_string().repeat(32),
                themes: vec![requesting_theme('1')],
                removed: vec![],
            };
            seeddesk_atomic_file::write(&path, delta.to_bytes().unwrap()).unwrap();
        };
        let read = || approvals::theme_permissions::read_under_home(locations.home()).unwrap();
        page.refresh();
        let pointer = package_action(&mut page, ":ReadPointer");
        let busy = lock::acquire(
            &lock::installation_lock(&locations),
            LockPurpose::Installation,
            Wait::Yes,
        )
        .unwrap()
        .unwrap();
        press(&mut page, &pointer, &[]);
        assert!(page.notice.is_some());
        assert!(read().decisions().is_empty());
        drop(busy);
        press(&mut page, &pointer, &[]);
        let installed = read().decisions()[0].request.clone();
        assert!(read().allows(&installed, ReadPointer));
        preview('b');
        page.refresh();
        let old = package_action(&mut page, ":ReadScreen");
        preview('c');
        press(&mut page, &old, &[]);
        assert!(page.notice.is_some());
        assert_eq!(read().decisions().len(), 1);
        let screen = package_action(&mut page, ":ReadScreen");
        assert_ne!(screen, old);
        press(&mut page, &screen, &[]);
        let previewed = read().decisions()[1].request.clone();
        assert!(
            matches!(&previewed.source, approvals::ThemeSource::Preview {owner, ..} if owner == &"c".repeat(32))
        );
        assert!(read().allows(&previewed, ReadScreen));
        assert!(!read().allows(&previewed, ReadPointer));
        assert!(read().allows(&installed, ReadPointer));
        assert!(!read().allows(&installed, ReadScreen));
        std::fs::remove_file(path).unwrap();
        page.refresh();
        let deny = package_action(&mut page, ":deny");
        press(&mut page, &deny, &[]);
        assert!(!read().allows(&installed, ReadPointer));
        assert!(read().allows(&previewed, ReadScreen));
        draw(page);
    }

    fn installed_app(
        title: impl Into<String>,
        build: &str,
        installed: Option<String>,
        offered: bool,
    ) -> seeddesk_asset_repositories::installation::InstalledApplication {
        seeddesk_asset_repositories::installation::InstalledApplication {
            title: title.into(),
            build: build.to_owned(),
            build_inputs: None,
            kept: "0123456789abcdef".to_owned(),
            installed,
            installed_inputs: None,
            offered,
        }
    }

    #[track_caller]
    fn write_installation(
        locations: &Locations,
        name: &RepositoryName,
        installed: &mut Installation,
    ) {
        use seeddesk_asset_repositories::lock::{self, LockPurpose, Wait};
        let held = lock::acquire(
            &lock::installation_lock(locations),
            LockPurpose::Installation,
            Wait::Yes,
        )
        .unwrap()
        .unwrap();
        installation::write(locations, name, installed, &held).unwrap();
    }

    /// Paint the page as the window shows it, keeping the frame for
    /// `SEEDDESK_APP_FRAME_DIR`.
    #[track_caller]
    fn draw(page: AssetRepositories) -> App {
        keep_form("Asset Repositories", Box::new(page), 780, 700).0
    }

    fn paint_form(app: &App) {
        let _ = keep_rendered(app.width, app.height, 1, |canvas| paint::frame(canvas, app));
    }

    /// Walk every page in both languages. Theme choices follow the add form
    /// and may occupy further pages. Each group must arrive exactly once,
    /// with its heading, personal choices and actions still together.
    #[track_caller]
    fn walk_bilingual_pages(
        page: &mut AssetRepositories,
        app: &mut App,
        mut check: impl FnMut(usize, &View, &View, &App),
    ) -> usize {
        use seeddesk_locale::Language;
        let mut choices = crate::service_locale::in_language(Language::English, || {
            page.choices(page.theme_grants.as_ref().unwrap())
                .groups(None)
                .1
        })
        .into_iter();
        let total = page.pages().1.len();
        assert!(total > 1);
        for index in 0..total {
            let english = crate::service_locale::in_language(Language::English, || page.view());
            let german = crate::service_locale::in_language(Language::German, || page.view());
            assert_eq!(page.page, index);
            let end_of_form = english
                .rows
                .iter()
                .position(|row| matches!(row.id.as_str(), "add" | "add-earlier-data:cancel"))
                .unwrap();
            let mut permissions = &english.rows[end_of_form + 1..];
            while !permissions.is_empty() {
                let group = choices.next().expect("unexpected theme choice");
                permissions = permissions
                    .strip_prefix(group.as_slice())
                    .expect("missing, split or reordered theme choices");
            }
            assert_eq!(
                english
                    .rows
                    .iter()
                    .map(|row| (&row.id, &row.action_id))
                    .collect::<Vec<_>>(),
                german
                    .rows
                    .iter()
                    .map(|row| (&row.id, &row.action_id))
                    .collect::<Vec<_>>()
            );
            for (language, view) in [
                (Language::English, english.clone()),
                (Language::German, german.clone()),
            ] {
                assert!(
                    view.rows.len() <= 128 && view.rows.iter().all(|row| row.label.len() <= 4096)
                );
                crate::service_locale::in_language(language, || {
                    assert!(app.rebuild_presentation(view, None));
                });
                assert_eq!(page.page, index, "locale projection retains the page");
            }
            check(index, &english, &german, app);
            if index + 1 < total {
                let next = row(&german, "repositories:next").unwrap();
                press(page, next.action_id.as_ref().unwrap(), &[]);
            }
        }
        assert!(choices.next().is_none(), "missing theme choices");
        total
    }

    fn assert_permissions_only(view: &View) {
        let intro = view
            .rows
            .iter()
            .position(|row| row.id == "keeping")
            .unwrap();
        assert_eq!(view.rows[intro + 1].id, "repositories:range");
        assert!(view.rows.iter().any(|row| row.id.starts_with("package:")));
    }

    #[test]
    fn add_warns_exactly_when_a_removed_repository_of_the_name_left_app_data() {
        let (_home, locations, mut page) = page();
        let url = [("url-0", "https://example.invalid/team/notes.git")];
        press(&mut page, "add", &url);
        let view = page.view();
        assert!(
            row(&view, "add-earlier-data").is_none(),
            "no earlier data, no warning"
        );
        let notes = RepositoryName::parse("notes").unwrap();
        assert_eq!(
            configuration::read(&locations).unwrap().repositories.len(),
            1
        );
        press(&mut page, "remove:notes", &[]);
        assert!(configuration::read(&locations)
            .unwrap()
            .repositories
            .is_empty());

        std::fs::create_dir_all(locations.app_data_directory(&notes).join("editor")).unwrap();
        let url = [("url-1", "https://example.invalid/team/notes.git")];
        press(&mut page, "add", &url);
        let view = page.view();
        assert!(row(&view, "add-earlier-data").is_some());
        assert!(row(&view, "add-earlier-data:about")
            .unwrap()
            .label
            .contains("\u{201c}notes\u{201d}"));
        assert!(row(&view, "add").is_none(), "the warning stands in for Add");
        assert!(
            configuration::read(&locations)
                .unwrap()
                .repositories
                .is_empty(),
            "nothing is added before the person accepts"
        );

        press(&mut page, "add-earlier-data:cancel", &url);
        let view = page.view();
        assert!(row(&view, "add-earlier-data").is_none());
        assert!(row(&view, "add").is_some());
        assert!(configuration::read(&locations)
            .unwrap()
            .repositories
            .is_empty());

        press(&mut page, "add", &url);
        press(&mut page, "add-earlier-data:add", &url);
        let view = page.view();
        assert!(row(&view, "add-earlier-data").is_none());
        let listed = configuration::read(&locations).unwrap().repositories;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, notes);
    }

    const NOTES_URL: &str = "https://me:token@example.invalid/team/notes.git";

    /// Test fixture: `notes` added from `NOTES_URL` (credentials kept), cloned, and installed into
    /// `layer` with the Mutator's installation hold.
    fn notes_installed(
        layer: &Arc<FakeLayer>,
    ) -> (Directory, Locations, AssetRepositories, RepositoryName) {
        use seeddesk_asset_repositories::{
            holds::{Binding, HoldKind},
            installation::INSTALLATION_HOLDER,
        };
        let home = Directory::new("asset-repositories");
        let locations = Locations::under_home(&home.path);
        let mut page = AssetRepositories::at(Some(locations.clone()), layer.clone());
        page.refresh();
        let notes = RepositoryName::parse("notes").unwrap();
        configuration::add(&locations, NOTES_URL, None).unwrap();
        pushed_clone(&home.path, &locations.clone_directory(&notes));
        set_status(
            &locations,
            "notes",
            RepositoryStatus::new(
                "https://example.invalid/team/notes.git",
                CloneState::Ready,
                1,
            ),
        );
        let build = commit('1');
        let mut installed = Installation::default();
        installed.applications.insert(
            "notes".to_owned(),
            installed_app("Notes", &build, Some(build.clone()), true),
        );
        write_installation(&locations, &notes, &mut installed);
        holds::hold(
            &locations,
            &notes,
            HoldKind::Installation,
            INSTALLATION_HOLDER,
            Binding::Durable,
            1,
        )
        .unwrap();
        let mut application = FakeApplication::new("notes", "Notes");
        application.repository = Some("notes".to_owned());
        layer.hold(application, &build, None);
        page.refresh();
        (home, locations, page, notes)
    }

    #[track_caller]
    fn git(directory: &std::path::Path, arguments: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(arguments)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn pushed_clone(home: &std::path::Path, clone: &std::path::Path) {
        let remote = home.join("remote.git");
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "--quiet", "--bare"]);
        std::fs::create_dir_all(clone).unwrap();
        git(clone, &["init", "--quiet"]);
        git(
            clone,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(
            clone,
            &["commit", "--quiet", "--allow-empty", "-m", "pushed"],
        );
        git(
            clone,
            &["push", "--quiet", "origin", "HEAD:refs/heads/main"],
        );
        git(clone, &["fetch", "--quiet", "origin"]);
    }

    /// A commit only the clone at `clone` holds, as a landing makes while
    /// pushing is off.
    fn land(clone: &std::path::Path) {
        git(
            clone,
            &["commit", "--quiet", "--allow-empty", "-m", "landed"],
        );
    }

    fn listed(locations: &Locations) -> Vec<RepositoryName> {
        configuration::read(locations)
            .unwrap()
            .repositories
            .into_iter()
            .map(|entry| entry.name)
            .collect()
    }

    #[test]
    fn remove_asks_before_deleting_commits_only_this_computer_has() {
        let layer = Arc::new(FakeLayer::new(48));
        let (_home, locations, mut page, notes) = notes_installed(&layer);
        let clone = locations.clone_directory(&notes);
        land(&clone);
        land(&clone);

        press(&mut page, "remove:notes", &[]);
        let view = page.view();
        assert_eq!(view.notice, None);
        assert_eq!(
            label(&view, "remove-question:notes"),
            "2 commits in this repository exist only on this computer: they were never sent to the repository's address. Removing the repository deletes them for good."
        );
        assert_eq!(
            label(&view, "remove-confirm:notes"),
            "Remove and delete 2 commits"
        );
        assert!(row(&view, "remove:notes").is_none());
        let german =
            crate::service_locale::in_language(seeddesk_locale::Language::German, || page.view());
        assert_eq!(
            label(&german, "remove-question:notes"),
            "2 Commits in diesem Repository sind nur auf diesem Computer vorhanden: Sie wurden nie an die Adresse des Repositorys gesendet. Wenn Sie das Repository entfernen, werden sie endgültig gelöscht."
        );
        assert_eq!(
            label(&german, "remove-confirm:notes"),
            "Entfernen und 2 Commits löschen"
        );
        assert_eq!(
            listed(&locations),
            std::slice::from_ref(&notes),
            "nothing removed yet"
        );
        assert!(clone.exists());
        assert!(!layer.builds().is_empty(), "its app is still installed");

        press(&mut page, "remove-cancel:notes", &[]);
        let view = page.view();
        assert!(row(&view, "remove-question:notes").is_none());
        assert!(row(&view, "remove:notes").is_some());
        // A confirmation the page no longer shows confirms nothing.
        press(&mut page, "remove-confirm:notes", &[]);
        assert_eq!(listed(&locations), std::slice::from_ref(&notes));

        press(&mut page, "remove:notes", &[]);
        press(&mut page, "remove-confirm:notes", &[]);
        assert_eq!(page.view().notice, None);
        assert!(listed(&locations).is_empty());
        assert!(layer.builds().is_empty(), "its app left the layer");
        assert!(!clone.exists(), "the confirmed clone is retired at once");
        assert_eq!(local_work::read(&locations, &notes), None);
        assert!(row(&page.view(), "kept:notes").is_none());
        draw(page);
    }

    #[test]
    fn remove_of_a_fully_pushed_clone_takes_one_press() {
        let layer = Arc::new(FakeLayer::new(48));
        let (_home, locations, mut page, notes) = notes_installed(&layer);
        press(&mut page, "remove:notes", &[]);
        assert!(row(&page.view(), "remove-question:notes").is_none());
        assert!(listed(&locations).is_empty());
        assert!(!locations.clone_directory(&notes).exists());
    }

    #[test]
    fn work_landing_after_the_confirmation_keeps_the_clone_until_confirmed_again() {
        let layer = Arc::new(FakeLayer::new(48));
        let (_home, locations, mut page, notes) = notes_installed(&layer);
        let clone = locations.clone_directory(&notes);
        land(&clone);
        press(&mut page, "remove:notes", &[]);
        assert_eq!(
            label(&page.view(), "remove-confirm:notes"),
            "Remove and delete the commit"
        );
        land(&clone);
        press(&mut page, "remove-confirm:notes", &[]);
        assert!(listed(&locations).is_empty(), "the list no longer has it");
        assert!(layer.builds().is_empty(), "its app left the layer");
        assert!(clone.exists(), "a commit nobody confirmed keeps the clone");
        let view = page.view();
        assert_eq!(
            label(&view, "kept:notes:local-work"),
            "Its clone is kept because 2 commits in it exist only on this computer. Deleting the clone deletes them for good."
        );
        assert_eq!(
            label(&view, "remove-kept:notes"),
            "Delete 2 commits and finish removing"
        );
        let german =
            crate::service_locale::in_language(seeddesk_locale::Language::German, || page.view());
        assert_eq!(
            label(&german, "remove-kept:notes"),
            "2 Commits löschen und das Entfernen abschließen"
        );

        press(&mut page, "remove-kept:notes", &[]);
        assert_eq!(page.view().notice, None);
        assert!(!clone.exists());
        assert_eq!(local_work::read(&locations, &notes), None);
        let view = page.view();
        assert!(row(&view, "kept:notes").is_none());
        assert!(row(&view, "remove-kept:notes").is_none());
        draw(page);
    }

    #[test]
    fn remove_of_a_clone_git_cannot_read_says_so_and_removes_nothing() {
        let layer = Arc::new(FakeLayer::new(48));
        let (_home, locations, mut page, notes) = notes_installed(&layer);
        let clone = locations.clone_directory(&notes);
        std::fs::remove_dir_all(clone.join(".git")).unwrap();
        std::fs::create_dir_all(clone.join(".git")).unwrap();
        press(&mut page, "remove:notes", &[]);
        assert!(page.view().notice.unwrap().starts_with(
            "SeedDesk could not check whether this repository holds commits that exist only on this computer, so it was not removed."
        ));
        assert_eq!(listed(&locations), [notes]);
    }

    #[test]
    fn remove_takes_the_apps_out_and_retires_the_clone_at_once() {
        let layer = Arc::new(FakeLayer::new(48));
        let (_home, locations, mut page, notes) = notes_installed(&layer);
        press(&mut page, "remove:notes", &[]);
        assert_eq!(page.view().notice, None);
        assert!(layer.builds().is_empty(), "its app left the layer");
        assert!(installation::read(&locations, &notes).unwrap().is_none());
        assert!(!locations.clone_directory(&notes).exists());
        assert!(!status::read(&locations)
            .unwrap()
            .repositories
            .contains_key(&notes));
        assert!(!credentials::read(&locations)
            .unwrap()
            .repositories
            .contains_key(&notes));
        assert!(row(&page.view(), "kept:notes").is_none());
        draw(page);
    }

    #[test]
    fn add_takes_out_what_a_removed_repository_left_or_says_why_it_cannot() {
        use seeddesk_asset_repositories::lock::{self, LockPurpose, Wait};
        let layer = Arc::new(FakeLayer::new(48));
        let (_home, locations, mut page, notes) = notes_installed(&layer);
        layer.state().busy = 1;
        press(&mut page, "remove:notes", &[]);
        assert!(
            installation::read(&locations, &notes).unwrap().is_some(),
            "a busy layer keeps the record"
        );
        assert!(locations.clone_directory(&notes).exists());
        let listed = |locations: &Locations| configuration::read(locations).unwrap().repositories;

        // A Mutator's pass holds the installation lock.
        let held = lock::acquire(
            &lock::installation_lock(&locations),
            LockPurpose::Installation,
            Wait::No,
        )
        .unwrap()
        .unwrap();
        let url = [("url-0", NOTES_URL)];
        press(&mut page, "add", &url);
        let view = page.view();
        assert_eq!(
            view.notice.as_deref(),
            Some("SeedDesk is still taking away the apps it installed for “notes”, a repository removed from the list, so it has not added it yet. Add the repository again in a moment.")
        );
        assert_eq!(page.added, 0, "the address stays in its field");
        assert!(listed(&locations).is_empty());
        drop(held);

        press(&mut page, "add", &url);
        assert_eq!(page.view().notice, None);
        assert!(layer.builds().is_empty());
        assert!(installation::read(&locations, &notes).unwrap().is_none());
        assert_eq!(listed(&locations).len(), 1);
        assert_eq!(listed(&locations)[0].name, notes);
        draw(page);
    }

    #[test]
    fn add_names_the_hand_steps_for_an_unreadable_record() {
        let layer = Arc::new(FakeLayer::new(48));
        let (_home, locations, mut page, notes) = notes_installed(&layer);
        layer.state().refusing = Some("the layer refuses".to_owned());
        press(&mut page, "remove:notes", &[]);
        let url = [("url-0", NOTES_URL)];
        press(&mut page, "add", &url);
        let notice = page.view().notice.unwrap();
        assert!(
            notice.starts_with("SeedDesk could not take away the apps it installed for “notes”"),
            "{notice}"
        );
        assert_eq!(
            page.notice.as_ref().unwrap().raw_details(),
            ["the layer refuses"]
        );
        let folder = locations.installation_directory(&notes);
        seeddesk_atomic_file::write(folder.join("installation.json"), "{").unwrap();
        press(&mut page, "add", &url);
        let notice = page.view().notice.unwrap();
        assert!(
            notice.contains("/var/lib/seeddesk/maintenance/seeddeskctl-account user-applications"),
            "{notice}"
        );
        assert!(
            notice.contains(&format!("mv \"{}\"", folder.display())),
            "{notice}"
        );
        assert!(configuration::read(&locations)
            .unwrap()
            .repositories
            .is_empty());

        std::fs::remove_dir_all(&folder).unwrap();
        press(&mut page, "add", &url);
        assert_eq!(page.view().notice, None);
        assert_eq!(
            configuration::read(&locations).unwrap().repositories.len(),
            1
        );
        draw(page);
    }

    #[test]
    fn theme_only_repositories_show_installed_themes_from_the_shared_catalogue() {
        let (_home, locations, mut page) = page();
        press(
            &mut page,
            "add",
            &[("url-0", "https://example.invalid/art-assets.git")],
        );
        let name = configuration::read(&locations).unwrap().repositories[0]
            .name
            .to_string();
        configuration::set_trust(
            &locations,
            &RepositoryName::parse(&name).unwrap(),
            RepositoryTrust::External,
            Some(&commit('a')),
        )
        .unwrap();
        let path = write_catalogue(
            &locations,
            vec![repo_theme(&name, "paper", "Warm paper", &commit('a'))],
        );
        page.refresh();
        let view = page.view();
        assert_eq!(view.title, "Asset Repositories");
        assert!(row(&view, &format!("themes:{name}")).is_some());
        assert_eq!(
            label(&view, &format!("themes:{name}:detail:0")),
            "Warm paper"
        );
        std::fs::remove_file(path).unwrap();
        page.refresh();
        assert!(row(&page.view(), &format!("themes:{name}")).is_none());
    }

    fn trust_of(locations: &Locations, name: &str) -> (RepositoryTrust, Option<String>) {
        let configuration = configuration::read(locations).unwrap();
        let entry = configuration
            .repository(&RepositoryName::parse(name).unwrap())
            .unwrap();
        (entry.trust, entry.approved_commit.clone())
    }

    fn ready(url: &str, head: &str, upstream: &str) -> RepositoryStatus {
        let mut known = RepositoryStatus::new(url, CloneState::Ready, 1);
        known.branch = Some("main".to_owned());
        known.head = Some(head.to_owned());
        known.upstream = Some(upstream.to_owned());
        known
    }

    fn app(
        id: &str,
        title: &str,
        background: bool,
        capabilities: seeddesk_asset_repositories::AppCapabilities,
    ) -> seeddesk_asset_repositories::AppManifestSummary {
        seeddesk_asset_repositories::AppManifestSummary {
            id: id.to_owned(),
            title: title.to_owned(),
            background,
            open_path: false,
            noninteractive: false,
            capabilities,
        }
    }

    fn profile_of(
        apps: Vec<seeddesk_asset_repositories::AppManifestSummary>,
        themes: &[&str],
    ) -> seeddesk_asset_repositories::RepositoryRiskProfile {
        seeddesk_asset_repositories::RepositoryCapabilitySummary {
            apps: apps.into_iter().map(|app| (app.id.clone(), app)).collect(),
            themes: themes.iter().map(|theme| (*theme).to_owned()).collect(),
            theme_modules: BTreeMap::new(),
            theme_permissions: Default::default(),
            theme_effects: Default::default(),
            problems: Vec::new(),
        }
        .risk_profile()
    }

    fn offline() -> seeddesk_asset_repositories::RepositoryRiskProfile {
        profile_of(vec![app("clock", "Clock", false, Default::default())], &[])
    }

    fn inspected(
        mut known: RepositoryStatus,
        commit: &str,
        profile: seeddesk_asset_repositories::RepositoryRiskProfile,
    ) -> RepositoryStatus {
        known.candidate_profile = Some(CandidateProfile {
            commit: commit.to_owned(),
            profile,
        });
        known
    }

    fn approved_record(locations: &Locations, name: &str) -> Option<ApprovedRepository> {
        approvals::read(locations)
            .unwrap()
            .repository(&RepositoryName::parse(name).unwrap())
            .cloned()
    }

    fn approves(view: &View, name: &str) -> Option<String> {
        let button = row(view, &format!("approve:{name}")).unwrap();
        assert_eq!(button.kind, seeddesk_control_ui::RowKind::Button);
        let action = button.action_id.as_deref()?;
        assert!(button.enabled, "{action}");
        Some(
            action
                .strip_prefix(&format!("approve:{name}:"))
                .unwrap()
                .to_owned(),
        )
    }

    fn chosen(view: &View, id: &str) -> bool {
        match row(view, id).unwrap().kind {
            seeddesk_control_ui::RowKind::Choice(chosen)
            | seeddesk_control_ui::RowKind::Check(chosen) => chosen,
            ref other => panic!("{id} is {other:?}"),
        }
    }

    #[test]
    fn a_new_repository_is_external_and_builds_nothing_until_a_commit_is_approved() {
        let (first, second) = (commit('a'), commit('b'));
        let url = "https://example.invalid/team/apps.git";
        let (_home, locations, mut page) = page();
        let view = page.view();
        assert!(
            chosen(&view, "add-trust:external"),
            "external is the default"
        );
        assert!(!chosen(&view, "add-trust:co_dev"));
        let warning = label(&view, "add-trust:about");
        assert!(
            warning.contains("Its apps run in a sandbox limited to what they declare")
                && warning.contains("except an app asking for full access")
                && warning.contains("SeedDesk warns you about first")
                && warning.contains("until you approve a commit")
                && warning.contains("out of its own checks and Mutator chats"),
            "{warning}"
        );
        assert!(!warning.contains("yet"), "{warning}");
        press(&mut page, "add", &[("url-0", url)]);
        assert_eq!(page.notice, None);
        assert_eq!(
            trust_of(&locations, "apps"),
            (RepositoryTrust::External, None)
        );

        // Before the clone exists there is nothing to approve, but the
        // button already holds its place.
        let view = page.view();
        assert!(chosen(&view, "trust:apps:external"));
        assert!(!chosen(&view, "trust:apps:co_dev"));
        assert_eq!(
            label(&view, "approval:apps"),
            "Nothing from this repository is built or installed until you approve a commit. Once SeedDesk has cloned it, you can approve its newest commit here."
        );
        assert_eq!(label(&view, "approve:apps"), "Approve and install");
        assert_eq!(approves(&view, "apps"), None);
        assert!(!row(&view, "approve:apps").unwrap().enabled);

        // Cloned, the newest commit is offered, but it can be approved only
        // once the Mutator has read what it asks for.
        set_status(&locations, "apps", ready(url, &first, &first));
        page.refresh();
        let view = page.view();
        assert_eq!(
            label(&view, "approval:apps"),
            "Nothing from this repository has been built or installed yet. Its newest commit is aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa. Approve it only if you trust the people who wrote it."
        );
        assert_eq!(
            label(&view, "profile:apps"),
            "SeedDesk is reading what commit aaaaaaaaaa asks for from its manifests, without running any of it, while the Mutator is open. You can approve the commit once that is done."
        );
        assert_eq!(
            label(&view, "approve:apps"),
            "Approve and install commit aaaaaaaaaa"
        );
        assert_eq!(approves(&view, "apps"), None);
        assert!(!row(&view, "approve:apps").unwrap().enabled);

        set_status(
            &locations,
            "apps",
            inspected(ready(url, &first, &first), &first, offline()),
        );
        page.refresh();
        let view = page.view();
        assert_eq!(
            label(&view, "profile:apps"),
            "What commit aaaaaaaaaa asks for, as its manifests declare it:"
        );
        assert_eq!(
            label(&view, "profile:apps:risk"),
            "Lowest risk: its apps ask for no network, devices, sound recording, keyring or other apps. They use only their own data and the files you open with them. Any app may play sound."
        );
        assert_eq!(
            label(&view, "profile:apps:enforcement"),
            "SeedDesk runs these apps in a sandbox that holds each to what it declares here: beyond that, it sees only its own data folder and the files you open or choose for it. An app without network access cannot open links, hand files to other programs or start emails, unless it has Control Desktop. What you save or print from it can still carry anything it put there. Apps can also pass data to each other in ways no sandbox stops, for example through the clipboard, which the next app you switch to can read, or through window titles. If another app by the same people has network access, this app's data can leave through it. SeedDesk builds no later commit that asks for more until you approve it."
        );
        assert_eq!(label(&view, "profile:apps:app:clock"), "clock: no network.");
        assert_eq!(approves(&view, "apps").as_deref(), Some(first.as_str()));
        let order = view
            .rows
            .iter()
            .map(|row| row.id.as_str())
            .filter(|id| id.ends_with(":apps") || id.contains(":apps:"))
            .collect::<Vec<_>>();
        assert_eq!(
            order,
            [
                "repository:apps",
                "state:apps",
                "trust:apps:external",
                "trust:apps:co_dev",
                "approval:apps",
                "profile:apps",
                "profile:apps:risk",
                "profile:apps:enforcement",
                "profile:apps:app:clock",
                "approve:apps",
                "remove:apps"
            ]
        );
        draw(page);
        let mut page = page_at(Some(locations.clone()));
        page.refresh();

        press(&mut page, &format!("approve:apps:{first}"), &[]);
        assert_eq!(page.notice, None);
        assert_eq!(
            trust_of(&locations, "apps"),
            (RepositoryTrust::External, Some(first.clone()))
        );
        let record = approved_record(&locations, "apps").unwrap();
        assert_eq!(record.commit, first);
        assert_eq!(record.apps.keys().collect::<Vec<_>>(), ["clock"]);
        let view = page.view();
        assert_eq!(
            label(&view, "approval:apps"),
            "You approved commit aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa. Its apps and themes stay at that commit until you choose to update."
        );
        assert_eq!(
            label(&view, "profile:apps"),
            "What commit aaaaaaaaaa, which you approved, asks for:"
        );
        assert_eq!(label(&view, "approve:apps"), "Update");
        assert_eq!(approves(&view, "apps"), None);

        // A fetch brings a newer commit: it is offered, never taken.
        set_status(
            &locations,
            "apps",
            inspected(ready(url, &first, &second), &second, offline()),
        );
        page.refresh();
        let view = page.view();
        assert_eq!(
            label(&view, "approval:apps"),
            "You approved commit aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa. A newer commit, bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb, is available. SeedDesk takes it only if you choose to update."
        );
        assert_eq!(
            label(&view, "diff:apps"),
            "This update adds no apps, themes or app permissions."
        );
        assert_eq!(label(&view, "approve:apps"), "Update to commit bbbbbbbbbb");
        assert_eq!(approves(&view, "apps").as_deref(), Some(second.as_str()));
        assert_eq!(
            trust_of(&locations, "apps").1.as_deref(),
            Some(first.as_str()),
            "nothing is approved by a fetch"
        );
        press(&mut page, &format!("approve:apps:{second}"), &[]);
        assert_eq!(page.notice, None);
        assert_eq!(
            trust_of(&locations, "apps"),
            (RepositoryTrust::External, Some(second.clone()))
        );
        assert_eq!(approved_record(&locations, "apps").unwrap().commit, second);
        let view = page.view();
        assert_eq!(
            label(&view, "approval:apps"),
            "You approved commit bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb. SeedDesk builds and installs it while the Mutator is open."
        );
        assert_eq!(approves(&view, "apps"), None);
        draw(page);
    }

    #[test]
    fn a_press_after_the_offer_changed_approves_nothing_and_says_so() {
        let (first, second) = (commit('a'), commit('b'));
        let (_home, locations, mut page) = apps_repo();
        set_status(&locations, "apps", ready(APPS_URL, &first, &second));
        page.refresh();
        // The offered commit itself, before the Mutator has read it, is
        // refused too.
        for stale in [
            first.as_str(),
            commit('c').as_str(),
            "nonsense",
            second.as_str(),
        ] {
            press(&mut page, &format!("approve:apps:{stale}"), &[]);
            assert_eq!(
                page.view().notice.as_deref(),
                Some(STALE_APPROVAL),
                "{stale}"
            );
            assert_eq!(trust_of(&locations, "apps").1, None);
        }
        configuration::set_trust(
            &locations,
            &RepositoryName::parse("apps").unwrap(),
            RepositoryTrust::CoDev,
            None,
        )
        .unwrap();
        page.refresh();
        assert!(row(&page.view(), "approve:apps").is_none());
        press(&mut page, &format!("approve:apps:{second}"), &[]);
        assert_eq!(trust_of(&locations, "apps"), (RepositoryTrust::CoDev, None));
    }

    #[test]
    fn the_add_form_adds_a_development_repository_only_when_chosen() {
        let (_home, locations, mut page) = page();
        press(
            &mut page,
            "add-trust:co_dev",
            &[("url-0", "file:///srv/mine.git")],
        );
        let view = page.view();
        assert!(chosen(&view, "add-trust:co_dev"));
        assert!(!chosen(&view, "add-trust:external"));
        let about = &row(&view, "add-trust:about").unwrap().label;
        assert!(
            about.starts_with("Choose this only for a repository you develop yourself.")
                && about.contains("built and installed without asking")
                && about.ends_with(
                    "Its apps run in the same sandbox as an external repository's, limited \
                     to what they declare, except an app asking for full access."
                ),
            "{about}"
        );
        assert!(!about.contains("not sandboxed"), "{about}");
        // Every language says the same: these apps are sandboxed like
        // external ones, and the two kinds still read differently.
        for language in seeddesk_locale::Language::ALL {
            let about = |key| {
                crate::service_locale::CATALOG
                    .format(language, key, &[], None)
                    .unwrap()
            };
            assert_ne!(
                about("repository.add.co_dev.about"),
                about("repository.add.external.about"),
                "{language:?}"
            );
        }
        let german =
            crate::service_locale::in_language(seeddesk_locale::Language::German, || page.view());
        assert!(
            row(&german, "add-trust:about").unwrap().label.ends_with(
                "Seine Apps laufen in derselben Sandbox wie die eines externen Repositorys, \
                 die nur erlaubt, was sie angeben, außer einer App, die vollen Zugriff anfordert."
            ),
            "the German form says its apps are sandboxed too"
        );
        assert!(!locations.configuration().exists(), "choosing adds nothing");
        press(&mut page, "add", &[("url-0", "file:///srv/mine.git")]);
        assert_eq!(page.notice, None);
        assert_eq!(trust_of(&locations, "mine"), (RepositoryTrust::CoDev, None));
        let view = page.view();
        assert!(chosen(&view, "trust:mine:co_dev"));
        assert!(row(&view, "approval:mine").is_none());
        assert!(row(&view, "approve:mine").is_none());
        assert!(
            chosen(&view, "add-trust:external"),
            "the next repository is external again"
        );
        press(&mut page, "add", &[("url-1", "file:///srv/theirs.git")]);
        assert_eq!(
            trust_of(&locations, "theirs"),
            (RepositoryTrust::External, None)
        );
        draw(page);
    }

    #[test]
    fn a_rewritten_history_is_shown_as_refused_and_offers_no_update() {
        use seeddesk_asset_repositories::HistoryRewritten;
        let (approved, fetched, rewritten) = (commit('a'), commit('b'), commit('c'));
        let (_home, locations, mut page) = apps_repo();
        let name = RepositoryName::parse("apps").unwrap();
        configuration::approve_commit(&locations, &name, &approved).unwrap();
        let mut known = ready(APPS_URL, &approved, &fetched);
        known.history_rewritten = Some(HistoryRewritten {
            expected: fetched.clone(),
            found: rewritten.clone(),
            at_unix_ms: 3,
        });
        set_status(&locations, "apps", known);
        page.refresh();
        let view = page.view();
        assert_eq!(
            label(&view, "approval:apps"),
            "SeedDesk refused new history from this repository. Its branch was at commit bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb and now points to commit cccccccccccccccccccccccccccccccccccccccc, which does not continue from it: somebody rewrote its history. SeedDesk builds and installs nothing from the rewritten history, and what you approved before stays as it is. If you trust the change, remove the repository and add it again."
        );
        assert_eq!(label(&view, "approve:apps"), "Update");
        assert_eq!(approves(&view, "apps"), None, "no update is offered");
        for commit in [&fetched, &rewritten] {
            press(&mut page, &format!("approve:apps:{commit}"), &[]);
            assert_eq!(
                trust_of(&locations, "apps").1.as_deref(),
                Some(approved.as_str())
            );
        }
        let german =
            crate::service_locale::in_language(seeddesk_locale::Language::German, || page.view());
        assert_eq!(
            label(&german, "approval:apps"),
            "SeedDesk hat einen neuen Verlauf dieses Repositorys abgelehnt. Sein Branch stand auf Commit bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb und zeigt jetzt auf Commit cccccccccccccccccccccccccccccccccccccccc, der nicht daran anschließt: Jemand hat den Verlauf umgeschrieben. Aus dem umgeschriebenen Verlauf erstellt und installiert SeedDesk nichts, und was Sie zuvor freigegeben haben, bleibt, wie es ist. Wenn Sie der Änderung vertrauen, entfernen Sie das Repository und fügen Sie es erneut hinzu."
        );
        assert_eq!(label(&german, "approve:apps"), "Aktualisieren");

        configuration::set_trust(&locations, &name, RepositoryTrust::External, None).unwrap();
        page.refresh();
        let view = page.view();
        assert!(label(&view, "approval:apps").starts_with("SeedDesk refused new history"));
        assert_eq!(label(&view, "approve:apps"), "Approve and install");
        assert_eq!(approves(&view, "apps"), None);
        draw(page);
    }

    #[test]
    fn switching_kinds_keeps_the_running_commit_approved_and_development_forgets_it() {
        let head = "a".repeat(40);
        let newer = "b".repeat(40);
        let url = "file:///srv/apps.git";
        let (_home, locations, mut page) = page();
        configuration::add_with_trust(&locations, url, None, RepositoryTrust::CoDev).unwrap();
        set_status(
            &locations,
            "apps",
            inspected(ready(url, &head, &head), &head, offline()),
        );
        page.refresh();
        let view = page.view();
        assert!(chosen(&view, "trust:apps:co_dev"));
        assert!(row(&view, "approval:apps").is_none());

        press(&mut page, "trust:apps:external", &[]);
        assert_eq!(page.notice, None);
        assert_eq!(
            trust_of(&locations, "apps"),
            (RepositoryTrust::External, Some(head.clone())),
            "what runs now stays approved"
        );
        assert_eq!(
            approved_record(&locations, "apps").unwrap().commit,
            head,
            "with what it asks for"
        );
        let view = page.view();
        assert!(chosen(&view, "trust:apps:external"));
        press(&mut page, "trust:apps:external", &[]);
        assert_eq!(
            trust_of(&locations, "apps").1.as_deref(),
            Some(head.as_str()),
            "choosing the kind it already is changes nothing"
        );

        press(&mut page, "trust:apps:co_dev", &[]);
        assert_eq!(trust_of(&locations, "apps"), (RepositoryTrust::CoDev, None));
        assert!(approved_record(&locations, "apps").is_none());
        assert!(row(&page.view(), "approval:apps").is_none());

        // Until the Mutator has read the checked-out commit, becoming
        // external approves nothing: the person approves it once read.
        set_status(&locations, "apps", ready(url, &head, &newer));
        page.refresh();
        press(&mut page, "trust:apps:external", &[]);
        assert_eq!(
            trust_of(&locations, "apps"),
            (RepositoryTrust::External, None)
        );
        assert!(approved_record(&locations, "apps").is_none());
        press(&mut page, "trust:apps:co_dev", &[]);

        // A profile of another commit than the one checked out approves
        // nothing either.
        set_status(
            &locations,
            "apps",
            inspected(ready(url, &head, &newer), &newer, offline()),
        );
        page.refresh();
        press(&mut page, "trust:apps:external", &[]);
        assert_eq!(
            trust_of(&locations, "apps"),
            (RepositoryTrust::External, None)
        );
        assert_eq!(
            approves(&page.view(), "apps").as_deref(),
            Some(newer.as_str())
        );
        press(&mut page, "trust:apps:co_dev", &[]);

        // A clone of another address, or one with no commit, approves
        // nothing when the repository becomes external.
        set_status(
            &locations,
            "apps",
            inspected(
                ready("file:///srv/other.git", &head, &head),
                &head,
                offline(),
            ),
        );
        page.refresh();
        press(&mut page, "trust:apps:external", &[]);
        assert_eq!(
            trust_of(&locations, "apps"),
            (RepositoryTrust::External, None)
        );
        draw(page);
    }

    #[test]
    fn a_refused_commit_is_said_plainly() {
        let refused = change_error(
            configuration::ChangeError::Commit("an approved commit is written in full".into()),
            "",
            None,
        );
        assert_eq!(
            refused.for_language(seeddesk_locale::Language::English),
            "SeedDesk can approve only a commit named in full, so nothing was changed."
        );
        assert_eq!(
            refused.for_language(seeddesk_locale::Language::German),
            "SeedDesk kann nur einen vollständig angegebenen Commit freigeben, daher wurde nichts geändert."
        );
        assert!(refused.raw_details().is_empty());
    }

    #[test]
    fn the_enforcement_note_says_whether_an_app_runs_outside_the_sandbox() {
        use seeddesk_asset_repositories::capabilities::RiskLevel;
        for level in [
            RiskLevel::IsolatedOffline,
            RiskLevel::LocalAccess,
            RiskLevel::NetworkAccess,
        ] {
            assert_eq!(
                profile::enforcement_key(level),
                "repository.risk.enforcement",
                "{level:?}"
            );
        }
        assert_eq!(
            profile::enforcement_key(RiskLevel::UnconfinedHost),
            "repository.risk.enforcement.unconfined"
        );
        for language in seeddesk_locale::Language::ALL {
            let note = |key| {
                crate::service_locale::CATALOG
                    .format(language, key, &[], None)
                    .unwrap()
            };
            assert_ne!(
                note("repository.risk.enforcement"),
                note("repository.risk.enforcement.unconfined"),
                "{language:?}"
            );
        }
    }

    #[test]
    fn trust_and_approval_messages_fit_a_form_row_in_every_language() {
        let commit = short_commit(&"f".repeat(64));
        assert_eq!(commit.len(), SHORT_COMMIT_CHARS);
        // The approval line names commits in full.
        let full = "f".repeat(64);
        let title = "ä".repeat(seeddesk_asset_repositories::capabilities::MAX_APP_TITLE_BYTES / 2);
        let channel =
            "c".repeat(seeddesk_asset_repositories::capabilities::MAX_CAPABILITY_APP_IPC_BYTES);
        let longest_name = "n".repeat(seeddesk_asset_repositories::name::MAX_NAME_BYTES);
        let folder = "f".repeat(1024);
        let messages: &[(&str, &[(&str, &str)])] = &[
            (
                "repository.add.earlier_installation.busy",
                &[("name", &longest_name)],
            ),
            (
                "repository.add.earlier_installation.failed",
                &[("name", &longest_name)],
            ),
            (
                "repository.add.earlier_installation.unreadable",
                &[("name", &longest_name), ("folder", &folder)],
            ),
            ("repository.trust.external", &[]),
            ("repository.trust.co_dev", &[]),
            ("repository.add.external.about", &[]),
            ("repository.add.co_dev.about", &[]),
            ("repository.approval.unknown", &[]),
            ("repository.approval.unknown.installed", &[]),
            ("repository.approval.waiting", &[("commit", &full)]),
            (
                "repository.approval.waiting.installed",
                &[("commit", &full)],
            ),
            ("repository.approval.applying", &[("commit", &full)]),
            ("repository.approval.current", &[("commit", &full)]),
            (
                "repository.approval.update",
                &[("approved", &full), ("newest", &full)],
            ),
            (
                "repository.approval.rewritten",
                &[("expected", &full), ("found", &full)],
            ),
            (
                "repository.installed.running",
                &[("installed", &full), ("approved", &full)],
            ),
            (
                "repository.installed.withheld",
                &[("installed", &full), ("approved", &full)],
            ),
            ("repository.installed.exceeds", &[("approved", &full)]),
            (
                "repository.approval.offer_changed",
                &[("old", &full), ("new", &full)],
            ),
            ("repository.fact.noninteractive", &[]),
            ("repository.approve", &[]),
            ("repository.approve.commit", &[("commit", &commit)]),
            ("repository.update", &[]),
            ("repository.update.commit", &[("commit", &commit)]),
            ("repository.approve.changed", &[]),
            ("repository.change.commit", &[]),
            ("repository.approvals.unreadable", &[]),
            ("repository.approve.unreadable", &[]),
            ("repository.approval.unrecorded", &[("commit", &full)]),
            ("repository.approve.again", &[("commit", &commit)]),
            ("repository.profile.inspecting", &[("commit", &commit)]),
            ("repository.profile.offered", &[("commit", &commit)]),
            ("repository.profile.approved", &[("commit", &commit)]),
            ("repository.profile.problems", &[]),
            ("repository.profile.problem.where", &[]),
            ("repository.profile.empty", &[]),
            ("repository.profile.themes", &[]),
            ("repository.profile.requests", &[]),
            (
                "repository.profile.request",
                &[("theme", &title), ("permission", &title)],
            ),
            ("repository.profile.theme_programs", &[]),
            ("repository.risk.isolated_offline.programs", &[]),
            ("repository.diff.theme_programs", &[]),
            ("repository.approval.programs", &[("commit", &full)]),
            ("repository.programs.unreadable", &[]),
            ("repository.approve.programs.unreadable", &[]),
            ("repository.add.external.theme_access", &[]),
            ("repository.add.co_dev.theme_access", &[]),
            ("repository.trust.programs", &[]),
            ("repository.profile.app.follow", &[("name", &title)]),
            ("repository.profile.app.title", &[("name", &title)]),
            ("repository.profile.domains", &[("name", &title)]),
            ("repository.risk.isolated_offline", &[]),
            ("repository.risk.local_access", &[]),
            ("repository.risk.network_access", &[]),
            ("repository.risk.unconfined_host", &[]),
            ("repository.risk.unconfined.heading", &[]),
            ("repository.risk.control_desktop", &[]),
            ("repository.risk.control_desktop.warning", &[]),
            (
                "repository.profile.control_desktop_warning",
                &[("name", &title)],
            ),
            (
                "repository.diff.control_desktop_warning",
                &[("name", &title)],
            ),
            ("repository.fact.control_desktop", &[]),
            ("repository.risk.enforcement", &[]),
            ("repository.risk.enforcement.unconfined", &[]),
            ("repository.risk.enforcement.domains", &[]),
            ("repository.fact.hid", &[("device", "ffff:ffff")]),
            ("repository.fact.app_ipc", &[("channel", &channel)]),
            ("repository.diff.no_new_apps_or_access", &[]),
            ("repository.diff.more", &[]),
            ("repository.diff.unrecorded", &[]),
            ("repository.diff.apps", &[]),
            ("repository.diff.themes", &[]),
            ("repository.diff.removed", &[]),
            ("repository.diff.app.follow", &[("name", &title)]),
            ("repository.diff.domains", &[("name", &title)]),
        ];
        for language in seeddesk_locale::Language::ALL {
            for (key, arguments) in messages {
                let text = crate::service_locale::CATALOG
                    .format(language, key, arguments, None)
                    .unwrap();
                assert!(text.len() <= MAX_RAW_ROW_BYTES, "{language:?} {key}");
            }
        }
        // The longest identities and actions stay within what a Form row
        // admits.
        let name = "n".repeat(seeddesk_asset_repositories::name::MAX_NAME_BYTES);
        assert!(format!("trust:{name}:external").len() <= 128);
        assert!(format!("{APPROVE_WITH_PROGRAMS}:{name}:{}", "f".repeat(64)).len() <= 256);
    }

    #[test]
    fn an_added_repository_is_listed_and_the_address_fields_start_empty_again() {
        let (_home, locations, mut page) = page();
        let view = page.view();
        assert!(row(&view, "none").is_some());
        assert!(row(&view, "add").unwrap().enabled);
        press(
            &mut page,
            "add",
            &[
                ("url-0", " https://example.invalid/team/our-apps.git "),
                ("branch-0", ""),
            ],
        );
        assert_eq!(page.notice, None);
        let listed = configuration::read(&locations).unwrap();
        assert_eq!(listed.repositories.len(), 1);
        let view = page.view();
        assert_eq!(row(&view, "repository:our-apps").unwrap().label, "our-apps");
        let state = &row(&view, "state:our-apps").unwrap().label;
        assert!(
            state.starts_with("https://example.invalid/team/our-apps.git, its default branch. Waiting to be cloned"),
            "{state}"
        );
        assert!(
            row(&view, "url-0").is_none(),
            "the fields start empty again"
        );
        assert!(row(&view, "url-1").is_some());
        assert!(row(&view, "none").is_none());
        draw(page);
    }

    #[test]
    fn a_pasted_sign_in_is_kept_apart_and_never_shown() {
        let token = TOKEN;
        let (_home, locations, mut page) = page();
        press(
            &mut page,
            "add",
            &[(
                "url-0",
                &format!("https://me:{token}@example.invalid/team/our-apps.git"),
            )],
        );
        assert_eq!(page.notice, None);
        let listed = configuration::read(&locations).unwrap();
        assert_eq!(
            listed.repositories[0].url,
            "https://example.invalid/team/our-apps.git"
        );
        assert!(credentials::read(&locations)
            .unwrap()
            .repositories
            .contains_key(&listed.repositories[0].name));
        let view = page.view();
        let state = &row(&view, "state:our-apps").unwrap().label;
        assert!(
            state.starts_with("https://example.invalid/team/our-apps.git, its default branch."),
            "{state}"
        );

        // A list and status with the sign-in in them, as a hand edit leaves
        // them.
        let old = format!("https://me:{token}@example.invalid/team/old.git");
        let mut configuration = listed.clone();
        configuration.repositories.push(RepositoryEntry {
            name: RepositoryName::parse("old").unwrap(),
            url: old.clone(),
            branch: None,
            trust: RepositoryTrust::CoDev,
            approved_commit: None,
        });
        seeddesk_atomic_file::write(
            locations.configuration(),
            configuration::render(&configuration),
        )
        .unwrap();
        let mut known = RepositoryStatus::new(&old, CloneState::FetchFailed, 1);
        known.message = Some(format!("The fetch of {old} failed."));
        known.detail = Some(format!("fatal: unable to access '{old}/': 403"));
        set_status(&locations, "old", known);
        page.refresh();
        let view = page.view();
        for row in &view.rows {
            assert!(!row.label.contains(token), "{}: {}", row.id, row.label);
        }
        assert_eq!(
            row(&view, "state:old").unwrap().label,
            "https://example.invalid/team/old.git, its default branch. The last fetch failed."
        );
        assert_eq!(
            label(&view, "state:old:status:detail:0"),
            "The fetch of https://example.invalid/team/old.git failed."
        );
        assert_eq!(
            label(&view, "state:old:status:git:detail:0"),
            "fatal: unable to access 'https://example.invalid/team/old.git/': 403"
        );

        press(
            &mut page,
            "add",
            &[("url-1", "https://me:bad%0A@example.invalid/team/other.git")],
        );
        assert_eq!(
            page.view().notice.as_deref(),
            Some("SeedDesk cannot safely take the sign-in out of this address: it holds an encoded control character, is not valid text, or names another address with a sign-in.")
        );
    }

    #[test]
    fn a_refused_address_says_why_and_saves_nothing() {
        let (_home, locations, mut page) = page();
        press(&mut page, "add", &[("url-0", "   ")]);
        assert_eq!(
            page.view().notice.as_deref(),
            Some("Enter the repository's address.")
        );
        press(
            &mut page,
            "add",
            &[
                ("url-0", "https://example.invalid/x.git"),
                ("branch-0", "a b"),
            ],
        );
        assert!(page
            .view()
            .notice
            .unwrap()
            .contains("not a branch name Git accepts"));
        assert!(!locations.configuration().exists());
        assert!(row(&page.view(), "url-0").is_some(), "what was typed stays");
    }

    #[test]
    fn an_address_seeddesk_does_not_reach_is_refused_with_its_reason() {
        let (_home, locations, mut page) = page();
        for (url, said) in [
            (
                concat!("http://me:gh", "p_secret0123456789@example.invalid/team/apps.git"),
                "“http://” addresses are not encrypted, so anyone between this computer and the repository could change the apps SeedDesk builds or read a sign-in. Use the repository's https:// or SSH address.",
            ),
            (
                "rsync://example.invalid/apps.git",
                "SeedDesk reaches a repository only at an https://, ssh://, file:// or user@host:path address, or in a folder on this computer, and “rsync://” is none of these.",
            ),
            (
                "ext::sh -c true",
                "SeedDesk does not hand a repository's address to another program with “ext::”. Use the repository's https:// or SSH address.",
            ),
            (
                concat!("ssh://me:gh", "p_secret0123456789@example.invalid/apps.git"),
                "This address holds a password, which SeedDesk takes out of an https:// address only. Use the https:// address, or sign in with an SSH key or your own Git credential helper.",
            ),
        ] {
            press(&mut page, "add", &[("url-0", url)]);
            assert_eq!(page.view().notice.as_deref(), Some(said), "{url}");
        }
        assert!(!locations.configuration().exists());
        assert!(!locations.credentials().exists());
    }

    #[test]
    fn remove_takes_a_repository_off_the_list() {
        let (_home, locations, mut page) = page();
        configuration::add(&locations, "https://example.invalid/apps.git", None).unwrap();
        page.refresh();
        assert!(row(&page.view(), "remove:apps").unwrap().enabled);
        press(&mut page, "remove:apps", &[]);
        assert!(configuration::read(&locations)
            .unwrap()
            .repositories
            .is_empty());
        assert!(row(&page.view(), "repository:apps").is_none());
        assert_eq!(page.notice, None);
    }

    /// A theme waiting for its update is no failure, and still said: it draws
    /// differently until the update is installed.
    #[test]
    fn an_installed_theme_waiting_for_its_update_is_said_without_calling_it_a_failure() {
        let (_home, locations, mut page) = page();
        configuration::add(&locations, "file:///srv/themes.git", None).unwrap();
        let said = |page: &mut AssetRepositories, detail: Option<&str>| {
            let mut known = RepositoryStatus::new("file:///srv/themes.git", CloneState::Ready, 1);
            known.report(
                "themes",
                false,
                "1 repository themes installed. Waits.",
                detail,
                2,
            );
            known.report("build", false, "Built.", Some("all of it"), 2);
            set_status(&locations, "themes", known);
            page.refresh();
            let rows = page.view();
            let text = rows
                .rows
                .iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(!text.contains("Built."), "{text}");
            assert!(
                !text.contains("An operation on this repository failed."),
                "{text}"
            );
            text.contains("Waits.")
        };
        assert!(!said(&mut page, None));
        assert!(said(&mut page, Some("moving: Waits.")));
    }

    #[test]
    fn each_state_reads_as_what_happened() {
        let (_home, locations, mut page) = page();
        for (url, branch) in [
            ("file:///srv/ready.git", None),
            ("file:///srv/empty.git", Some("apps")),
            ("file:///srv/broken.git", None),
            ("file:///srv/stale.git", None),
            ("file:///srv/cloning.git", None),
        ] {
            configuration::add(&locations, url, branch).unwrap();
        }
        let mut ready = RepositoryStatus::new("file:///srv/ready.git", CloneState::Ready, 1);
        ready.branch = Some("trunk".to_owned());
        ready.head = Some("a".repeat(40));
        ready.upstream = Some("a".repeat(40));
        ready.report("push", true, "The last push was refused.", None, 2);
        ready.report("build", false, "Built.", None, 2);
        set_status(&locations, "ready", ready);
        let mut empty = RepositoryStatus::new("file:///srv/empty.git", CloneState::Ready, 1);
        empty.branch = Some("apps".to_owned());
        set_status(&locations, "empty", empty);
        let mut broken = RepositoryStatus::new("file:///srv/broken.git", CloneState::Cloning, 1);
        broken.set(
            CloneState::CloneFailed,
            Some("The repository could not be cloned."),
            Some("fatal: repository not found"),
            2,
        );
        set_status(&locations, "broken", broken);
        let mut stale = RepositoryStatus::new("file:///srv/stale.git", CloneState::Ready, 1);
        stale.set(
            CloneState::FetchFailed,
            Some("The last fetch failed, so this clone may be behind the repository."),
            None,
            2,
        );
        set_status(&locations, "stale", stale);
        set_status(
            &locations,
            "cloning",
            RepositoryStatus::new("file:///srv/cloning.git", CloneState::Cloning, 1),
        );
        let mut kept = RepositoryStatus::new("file:///srv/old.git", CloneState::Ready, 1);
        kept.set(
            CloneState::Retiring,
            Some("Removed from the list. Its clone is kept while one thing still uses it."),
            None,
            2,
        );
        set_status(&locations, "old", kept);
        set_status(
            &locations,
            "gone",
            RepositoryStatus::new("file:///srv/gone.git", CloneState::Ready, 1),
        );
        page.refresh();
        let view = page.view();
        let state = |name: &str| row(&view, &format!("state:{name}")).unwrap().label.clone();
        assert_eq!(
            state("ready"),
            "file:///srv/ready.git, its default branch, “trunk”. Ready."
        );
        assert_eq!(
            label(&view, "state:ready:status:report:0:detail:0"),
            "The last push was refused."
        );
        assert_eq!(
            state("empty"),
            "file:///srv/empty.git, branch “apps”. Ready. This branch has no commits yet."
        );
        assert_eq!(
            state("broken"),
            "file:///srv/broken.git, its default branch. The clone failed."
        );
        assert_eq!(
            label(&view, "state:broken:status:detail:0"),
            "The repository could not be cloned."
        );
        assert_eq!(
            label(&view, "state:broken:status:git:detail:0"),
            "fatal: repository not found"
        );
        assert_eq!(
            state("stale"),
            "file:///srv/stale.git, its default branch. The last fetch failed."
        );
        assert!(
            label(&view, "state:stale:status:detail:0").ends_with("may be behind the repository.")
        );
        assert!(state("cloning").ends_with("Cloning now."));
        assert_eq!(
            row(&view, "kept:old").unwrap().label,
            "old: Being removed. Its apps and themes are no longer offered. SeedDesk deletes what is left of it, such as its clone and saved sign-in, while the Mutator is open, once nothing uses them any more."
        );
        assert_eq!(
            label(&view, "kept:old:detail:0"),
            "Removed from the list. Its clone is kept while one thing still uses it."
        );
        assert_eq!(
            row(&view, "kept:gone").unwrap().label,
            "gone: Being removed. Its apps and themes are no longer offered. SeedDesk deletes what is left of it, such as its clone and saved sign-in, while the Mutator is open, once nothing uses them any more.",
            "a removed repository whose clone the Mutator has not retired yet is being removed"
        );
        draw(page);
    }

    /// Simulates a Mutator pass holding the installation lock at removal so the Mutator finishes
    /// cleanup.
    #[test]
    fn a_removed_repository_is_shown_as_being_removed_until_nothing_of_it_remains() {
        use seeddesk_asset_repositories::lock::{self, LockPurpose, Wait};
        let (_home, locations, mut page) = page();
        configuration::add(
            &locations,
            "https://me:token@example.invalid/apps.git",
            None,
        )
        .unwrap();
        let name = RepositoryName::parse("apps").unwrap();
        let one = commit('1');
        configuration::set_trust(&locations, &name, RepositoryTrust::External, Some(&one)).unwrap();
        set_status(
            &locations,
            "apps",
            RepositoryStatus::new("https://example.invalid/apps.git", CloneState::Ready, 1),
        );
        let mut installed = Installation::default();
        installed.applications.insert(
            "notes".to_owned(),
            installed_app("Notes", &one, Some(one.clone()), true),
        );
        let held = lock::acquire(
            &lock::installation_lock(&locations),
            LockPurpose::Installation,
            Wait::No,
        )
        .unwrap()
        .unwrap();
        installation::write(&locations, &name, &mut installed, &held).unwrap();
        let catalogue =
            write_catalogue(&locations, vec![repo_theme("apps", "paper", "Paper", &one)]);
        page.refresh();
        assert!(row(&page.view(), "themes:apps").is_some());

        press(&mut page, "remove:apps", &[]);
        let view = page.view();
        assert!(row(&view, "repository:apps").is_none());
        assert!(row(&view, "themes:apps").is_none());
        assert_eq!(
            label(&view, "kept:apps"),
            "apps: Being removed. Its apps and themes are no longer offered. SeedDesk deletes what is left of it, such as its clone and saved sign-in, while the Mutator is open, once nothing uses them any more."
        );
        assert_eq!(label(&view, "kept:apps:installed:detail:0"), "Notes");
        assert_eq!(label(&view, "kept:apps:themes:detail:0"), "Paper");
        draw(page);
        let mut page = page_at(Some(locations.clone()));

        status::update(&locations, |status| {
            status.repositories.remove(&name);
        })
        .unwrap();
        installation::forget(&locations, &name, &held).unwrap();
        std::fs::remove_file(&catalogue).unwrap();
        page.refresh();
        assert_eq!(
            label(&page.view(), "kept:apps"),
            "apps: Being removed. Its apps and themes are no longer offered. SeedDesk deletes what is left of it, such as its clone and saved sign-in, while the Mutator is open, once nothing uses them any more.",
            "a kept sign-in is still something to remove"
        );
        credentials::forget_unlisted(&locations, &name).unwrap();
        page.refresh();
        assert!(
            row(&page.view(), "kept:apps").is_none(),
            "nothing of the repository remains"
        );
    }

    #[test]
    fn installed_apps_and_a_failed_build_are_on_the_repository_line() {
        let (_home, locations, mut page) = apps_repo();
        let mut known = RepositoryStatus::new(APPS_URL, CloneState::Ready, 1);
        known.branch = Some("main".to_owned());
        known.head = Some(commit('a'));
        known.report(
            "build",
            true,
            "notes could not be built from commit 2222222222: The compiler stopped. Its build from commit 1111111111 stays installed.",
            None,
            2,
        );
        known.report(
            "install",
            false,
            "Every app that built is installed.",
            None,
            2,
        );
        set_status(&locations, "apps", known);
        let mut installed = Installation::default();
        let two = commit('2');
        for (identifier, title, build, offered) in [
            ("notes", "Notes", Some(commit('1')), true),
            ("sketchpad", "Sketchpad", Some(two.clone()), false),
            ("drawing", "drawing", None, true),
        ] {
            installed.applications.insert(
                identifier.to_owned(),
                installed_app(title, &two, build, offered),
            );
        }
        write_installation(
            &locations,
            &RepositoryName::parse("apps").unwrap(),
            &mut installed,
        );
        page.refresh();
        let view = page.view();
        assert_eq!(
            label(&view, "state:apps"),
            "file:///srv/apps.git, its default branch, “main”. Ready. Installed: notes and sketchpad. \
             This desktop does not offer sketchpad now; it does once it has room."
        );
        assert_eq!(
            label(&view, "state:apps:status:report:0:detail:0"),
            "notes could not be built from commit 2222222222: The compiler stopped. Its build from commit 1111111111 stays installed."
        );
        draw(page);
    }

    #[test]
    fn an_unusable_list_says_where_it_is_and_cannot_be_added_to() {
        let (_home, locations, mut page) = page();
        std::fs::create_dir_all(locations.configuration_directory()).unwrap();
        seeddesk_atomic_file::write(locations.configuration(), "{ typo").unwrap();
        page.refresh();
        let view = page.view();
        let unreadable = &row(&view, "unreadable:detail:0").unwrap().label;
        assert!(unreadable.contains("is not valid"), "{unreadable}");
        assert_eq!(
            row(&view, "unreadable:path:detail:0").unwrap().label,
            locations.configuration().display().to_string()
        );
        assert!(!row(&view, "add").unwrap().enabled);
        draw(page);
    }

    #[test]
    fn a_full_list_stays_within_what_the_form_shows() {
        let (_home, locations, mut page) = page();
        for index in 0..configuration::MAX_REPOSITORIES {
            configuration::add(&locations, &format!("file:///srv/r{index}.git"), None).unwrap();
        }
        for index in 0..40 {
            let mut kept =
                RepositoryStatus::new(&format!("file:///srv/k{index}.git"), CloneState::Ready, 1);
            kept.set(
                CloneState::Retiring,
                Some("Removed from the list."),
                None,
                2,
            );
            set_status(&locations, &format!("k{index}"), kept);
        }
        use seeddesk_ui::appearance::theme::repository::{self, ThemePreview};
        write_catalogue(&locations, vec![]);
        let preview = ThemePreview {
            schema: repository::CATALOGUE_SCHEMA,
            owner: "c".repeat(32),
            themes: vec![requesting_theme('1')],
            removed: vec![],
        };
        seeddesk_atomic_file::write(
            repository::preview_path(locations.home()),
            preview.to_bytes().unwrap(),
        )
        .unwrap();
        page.refresh();
        // Every external repository keeps its approval and button, so the
        // full list spans pages, each within the Form's rows.
        let total = page.pages().1.len();
        assert!(total > 1);
        let mut kept_more = None;
        let mut approvals = 0;
        let mut theme_choices = 0;
        for index in 0..total {
            let view = page.view();
            assert_eq!(page.page, index);
            assert!(view.rows.len() <= 128, "{}", view.rows.len());
            assert!(view.rows.iter().all(|row| row.label.len() <= 4096));
            let add = view.rows.iter().position(|row| row.id == "add").unwrap();
            for (position, row) in view.rows.iter().enumerate() {
                if row.id.starts_with("package:") {
                    assert!(position > add);
                }
                if row.id.starts_with("package:") && row.id.ends_with(":ReadPointer") {
                    theme_choices += 1;
                }
            }
            approvals += view
                .rows
                .iter()
                .filter(|row| row.id.starts_with("approve:"))
                .count();
            kept_more = kept_more.or_else(|| row(&view, "kept-more").map(|row| row.label.clone()));
            if index + 1 < total {
                let next = row(&view, "repositories:next").unwrap();
                press(&mut page, next.action_id.as_ref().unwrap(), &[]);
            }
        }
        assert_eq!(approvals, configuration::MAX_REPOSITORIES);
        assert_eq!(theme_choices, 1);
        assert!(kept_more.unwrap().starts_with("24 more"));
        let view = page.view();
        let app = draw(page);
        assert_eq!(
            app.view.rows.len(),
            view.rows.len(),
            "the form shows this view"
        );
    }

    #[test]
    fn an_opening_page_reads_nothing_and_offers_no_change_until_its_first_refresh() {
        use seeddesk_ui::appearance::theme::repository;
        let (_home, locations, mut source) = page();
        press(
            &mut source,
            "add",
            &[("url-0", "https://example.invalid/kept.git")],
        );
        let name = configuration::read(&locations).unwrap().repositories[0]
            .name
            .clone();
        let catalogue = repository::catalogue_path(locations.home());
        std::fs::create_dir_all(catalogue.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&catalogue, b"damaged").unwrap();
        let mut page = page_at(Some(locations.clone()));
        let view = page.view();
        assert!(row(&view, "loading").is_some());
        assert!(
            row(&view, "none").is_none(),
            "unknown storage is not shown as an empty list"
        );
        assert!(row(&view, &format!("repository:{name}")).is_none());
        assert!(
            row(&view, "themes-unreadable").is_none(),
            "opening the page did not read the catalogue"
        );
        assert!(!row(&view, "add").unwrap().enabled);
        assert!(row(&view, "url-0").is_some() && row(&view, "branch-0").is_some());
        press(
            &mut page,
            "add",
            &[("url-0", "https://example.invalid/early.git")],
        );
        press(&mut page, &format!("remove:{name}"), &[]);
        assert_eq!(page.notice, None);
        assert_eq!(
            configuration::read(&locations).unwrap().repositories.len(),
            1,
            "nothing was added or removed before the list was read"
        );
        assert!(row(&page.view(), "loading").is_some());

        page.refresh();
        let view = page.view();
        assert!(row(&view, "loading").is_none());
        assert!(row(&view, &format!("repository:{name}")).is_some());
        assert!(row(&view, "themes-unreadable").is_some());
        assert!(row(&view, "add").unwrap().enabled);
        assert!(row(&view, "url-0").is_some() && row(&view, "branch-0").is_some());
    }

    #[test]
    fn a_press_held_on_add_while_loading_cannot_activate_it_once_loaded() {
        let (_home, locations, cold) = cold_page();
        let mut loaded = page_at(Some(locations));
        loaded.refresh();
        let mut app = App::new(
            Text::new().unwrap(),
            "Asset Repositories",
            Box::new(cold),
            Box::new(|| {}),
            crate::form::STYLE,
        );
        app.resized(780, 800);
        let add = |app: &App| {
            app.layout()
                .into_iter()
                .find(|(index, _)| app.view.rows[*index].id == "add")
                .map(|(_, rect)| {
                    (
                        f64::from(rect.x + rect.width / 2),
                        f64::from(rect.y + rect.height / 2),
                    )
                })
                .unwrap()
        };
        let (x, y) = add(&app);
        app.press(x, y);
        assert!(app.pressed.is_none(), "a disabled Add takes no press");
        assert!(app.rebuild_presentation(loaded.view(), None));
        let (x, y) = add(&app);
        let row = app.view.rows.iter().find(|row| row.id == "add").unwrap();
        assert!(row.enabled);
        assert!(
            !app.enabled(row),
            "Add that just became available waits before it can be pressed"
        );
        app.release(x, y);
        assert!(app.pressed.is_none());
    }

    #[test]
    fn a_session_without_a_home_shows_no_list_and_adds_nothing() {
        let mut page = page_at(None);
        let view = page.view();
        assert!(row(&view, "no-home").is_some());
        assert!(!row(&view, "add").unwrap().enabled);
        press(
            &mut page,
            "add",
            &[("url-0", "https://example.invalid/x.git")],
        );
        assert_eq!(page.notice, None);
    }
    #[test]
    fn german_repository_form_keeps_action_keys_names_and_drafts() {
        use seeddesk_locale::Language;
        let (_home, locations, mut page) = page();
        configuration::add(
            &locations,
            "https://example.invalid/Save.git",
            Some("{value}-a"),
        )
        .unwrap();
        page.refresh();
        let german_view = crate::service_locale::in_language(Language::German, || page.view());
        let mut app = draw(page);
        app.fields
            .get_mut("url-0")
            .unwrap()
            .set("https://example.invalid/{detail}-ä.git");
        app.fields.get_mut("branch-0").unwrap().set("Save-{value}");
        crate::service_locale::in_language(Language::German, || {
            assert!(app.rebuild_presentation(german_view, None));
            assert!(app
                .view
                .rows
                .iter()
                .any(|row| row.id == "add" && row.label == "Repository hinzufügen"));
            assert!(app
                .view
                .rows
                .iter()
                .any(|row| row.id == "repository:save" && row.label == "save"));
            assert_eq!(row(&app.view, "state:save").unwrap().label,
                "https://example.invalid/Save.git, Branch „{value}-a“. Wartet auf das Klonen. SeedDesk klont das Repository, während Mutator geöffnet ist.");
            assert_eq!(
                app.fields["url-0"].text().as_bytes(),
                "https://example.invalid/{detail}-ä.git".as_bytes()
            );
            assert_eq!(
                app.fields["branch-0"].text().as_bytes(),
                "Save-{value}".as_bytes()
            );
            assert!(app
                .view
                .rows
                .iter()
                .any(|row| row.id == "remove:save" && row.label == "save entfernen"));
            paint_form(&app);
        });
    }

    #[test]
    fn maximum_repository_form_pages_keep_raw_catalogue_data_and_drafts() {
        use seeddesk_ui::appearance::theme::repository::MAX_THEMES;
        let (_home, locations, mut page) = page();
        let first = commit('a');
        for index in 0..configuration::MAX_REPOSITORIES {
            configuration::add(&locations, &format!("file:///srv/r{index:02}.git"), None).unwrap();
            configuration::set_trust(
                &locations,
                &RepositoryName::parse(&format!("r{index:02}")).unwrap(),
                RepositoryTrust::External,
                Some(&first),
            )
            .unwrap();
        }
        let path = write_catalogue(
            &locations,
            (0..MAX_THEMES)
                .map(|index| {
                    // One repository needs several continuation rows; all
                    // remaining repositories also have opaque theme names.
                    let repository = if index < 64 { 0 } else { 1 + (index - 64) % 31 };
                    repo_theme(
                        &format!("r{repository:02}"),
                        &format!("t{index:03}"),
                        &format!("Save {{detail}} {index:03}-{}", "ä".repeat(110)),
                        &first,
                    )
                })
                .collect(),
        );
        page.refresh();
        let cached = Arc::clone(&page.themes);
        let mut expected = BTreeMap::new();
        for entry in &page.configuration.as_ref().unwrap().repositories {
            expected.insert(
                format!("themes:{}", entry.name),
                cached
                    .themes
                    .iter()
                    .filter(|theme| theme.repository.as_deref() == Some(entry.name.as_str()))
                    .map(|theme| theme.theme.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
        assert!(expected["themes:r00"].len() > MAX_RAW_ROW_BYTES);
        let unknown = "opaque {detail} ä\n".repeat(600);
        let malformed = serde_json::to_vec(&BTreeMap::from([(unknown, 1)])).unwrap();
        seeddesk_atomic_file::write(&path, malformed).unwrap();
        page.refresh();
        let error = page.catalogue.as_ref().unwrap().error().unwrap().to_owned();
        assert!(error.len() > MAX_RAW_ROW_BYTES);
        assert!(
            Arc::ptr_eq(&cached, &page.themes),
            "a bad catalogue keeps the prior themes"
        );
        expected.insert("themes-unreadable".into(), error);
        // A reread would discard the cached configuration and catalogue.
        // Paging and language projection must still show every cached row.
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(locations.configuration()).unwrap();

        let mut app = draw(page_at(None));
        let address = "https://example.invalid/{detail}-ä.git";
        let branch = "Save-{value}-ä";
        app.fields.get_mut("url-0").unwrap().set(address);
        app.fields.get_mut("branch-0").unwrap().set(branch);
        let total_pages = page.pages().1.len();
        let mut raw = BTreeMap::<String, String>::new();
        let mut removals = std::collections::BTreeSet::new();
        let total = walk_bilingual_pages(&mut page, &mut app, |index, english, german, app| {
            assert_eq!(english.title, "Asset Repositories");
            assert_eq!(german.title, "Asset-Repositories");
            assert!(label(german, "about").starts_with("Apps und Designs"));
            assert_eq!(
                label(german, "repositories:range"),
                format!("Seite {} von {total_pages}.", index + 1)
            );
            assert_eq!(label(german, "repositories:previous"), "Vorherige Seite");
            assert_eq!(label(german, "repositories:next"), "Nächste Seite");
            for (one, other) in english.rows.iter().zip(&german.rows) {
                if one.id.starts_with("themes:") && !one.id.contains(":detail:") {
                    assert_eq!(
                        one.label,
                        "Themes from this repository are available. Choose them in Appearance."
                    );
                    assert_eq!(other.label, "Designs aus diesem Repository sind verfügbar. Wählen Sie sie unter „Erscheinungsbild“ aus.");
                }
                if one.id == "themes-unreadable" {
                    assert_eq!(other.label, "Die Designliste konnte nicht aktualisiert werden. Die zuvor verfügbaren Designs werden weiterhin verwendet.");
                }
                if let Some((origin, _)) = one.id.rsplit_once(":detail:") {
                    assert_eq!(one.label.as_bytes(), other.label.as_bytes());
                    raw.entry(origin.into()).or_default().push_str(&one.label);
                }
                if one.id.starts_with("remove:") {
                    removals.insert(one.id.clone());
                    assert!(one.enabled && other.enabled);
                }
            }
            assert_eq!(app.fields["url-0"].text().as_bytes(), address.as_bytes());
            assert_eq!(app.fields["branch-0"].text().as_bytes(), branch.as_bytes());
        });
        assert_eq!(raw, expected);
        assert_eq!(removals.len(), configuration::MAX_REPOSITORIES);
        assert!(removals.contains("remove:r00") && removals.contains("remove:r31"));
        let last = page.view();
        assert!(!row(&last, "repositories:next").unwrap().enabled);
        let previous = row(&last, "repositories:previous").unwrap();
        press(&mut page, previous.action_id.as_ref().unwrap(), &[]);
        assert_eq!(page.page, total - 2);
        assert!(Arc::ptr_eq(&cached, &page.themes));
        assert!(
            !locations.configuration().exists(),
            "paging writes no configuration"
        );
        paint_form(&app);
    }

    #[test]
    fn oversized_catalogue_error_remains_reachable_across_form_pages() {
        use seeddesk_ui::appearance::theme::repository;
        let (_home, locations, mut page) = page();
        let path = repository::catalogue_path(locations.home());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let unknown = "{detail}ä".repeat(MAX_LIST_ROWS * MAX_RAW_ROW_BYTES / 10 + 1);
        let malformed = serde_json::to_vec(&BTreeMap::from([(unknown, 1)])).unwrap();
        seeddesk_atomic_file::write(&path, malformed).unwrap();
        page.refresh();
        let expected = page.catalogue.as_ref().unwrap().error().unwrap().to_owned();
        assert!(expected.len() > MAX_LIST_ROWS * MAX_RAW_ROW_BYTES);
        std::fs::remove_file(path).unwrap();
        // Even a full page must leave room for both answers and the
        // explanation when Add discovers data from an earlier repository.
        page.earlier_data = Some(EarlierData {
            url: APPS_URL.into(),
            branch: None,
            trust: RepositoryTrust::External,
            name: RepositoryName::parse("apps").unwrap(),
        });
        let first = page.view();
        assert_eq!(first.rows.len(), 128);
        assert!(row(&first, "add-earlier-data:cancel").is_some());
        let mut app = draw(page_at(None));
        let mut raw = String::new();
        walk_bilingual_pages(&mut page, &mut app, |_, english, german, _| {
            if raw.len() == expected.len() {
                assert_permissions_only(english);
            } else {
                assert_eq!(
                    label(english, "themes-unreadable"),
                    "The theme list could not be updated. Previous available themes remain in use."
                );
                assert_eq!(
                    label(german, "themes-unreadable"),
                    "Die Designliste konnte nicht aktualisiert werden. Die zuvor verfügbaren Designs werden weiterhin verwendet."
                );
            }
            for (one, other) in english.rows.iter().zip(&german.rows) {
                if one.id.starts_with("themes-unreadable:detail:") {
                    assert_eq!(one.label.as_bytes(), other.label.as_bytes());
                    raw.push_str(&one.label);
                }
            }
        });
        assert_eq!(raw.as_bytes(), expected.as_bytes());
        assert!(!locations.configuration().exists());
    }

    #[test]
    fn admitted_installed_titles_and_reports_keep_bytes_and_context_on_every_page() {
        let (_home, locations, mut page) = apps_repo();
        let mut known = RepositoryStatus::new(APPS_URL, CloneState::CloneFailed, 1);
        known.branch = Some("main-{value}-ä".repeat(400));
        known.set(
            CloneState::CloneFailed,
            Some("opaque failure {detail} ä"),
            Some(&"Git raw {detail} ä\n".repeat(300)),
            2,
        );
        for index in 0..72 {
            known.report(
                &format!("build-{index:03}"),
                true,
                &format!("Report {index:03} {{detail}} {}", "ä".repeat(330)),
                None,
                2,
            );
        }
        set_status(&locations, "apps", known.clone());
        let first = format!("A Save {{detail}} {}", "ä".repeat(3500));
        let second = format!("Z Open {{value}} {}", "ß".repeat(3000));
        let sha = commit('a');
        let mut installed = Installation::default();
        installed.applications.insert(
            "one".into(),
            installed_app(first.clone(), &sha, Some(sha.clone()), true),
        );
        installed.applications.insert(
            "two".into(),
            installed_app(second.clone(), &sha, Some(sha.clone()), false),
        );
        write_installation(
            &locations,
            &RepositoryName::parse("apps").unwrap(),
            &mut installed,
        );
        page.refresh();
        assert_eq!(
            page.installations[&RepositoryName::parse("apps").unwrap()].applications["one"].title,
            first
        );
        let mut expected = BTreeMap::from([
            ("state:apps:address".into(), APPS_URL.to_owned()),
            ("state:apps:branch".into(), known.branch.clone().unwrap()),
            ("state:apps:status".into(), known.message.clone().unwrap()),
            (
                "state:apps:status:git".into(),
                bounded_text(known.detail.as_ref().unwrap(), MAX_SHOWN_DETAIL_BYTES),
            ),
            ("state:apps:installed".into(), format!("{first}, {second}")),
            ("state:apps:unoffered".into(), second),
        ]);
        for (index, report) in known.reports.values().enumerate() {
            expected.insert(
                format!("state:apps:status:report:{index}"),
                report.message.clone(),
            );
        }
        assert!(expected["state:apps:status:git"].len() <= MAX_SHOWN_DETAIL_BYTES);
        assert!(expected["state:apps:status:git"].ends_with('…'));
        std::fs::remove_file(locations.configuration()).unwrap();
        std::fs::remove_file(locations.status_file()).unwrap();
        let mut app = draw(page_at(None));
        app.fields
            .get_mut("url-0")
            .unwrap()
            .set("opaque-{detail}-ä");
        app.fields
            .get_mut("branch-0")
            .unwrap()
            .set("branch-{value}-ß");
        let mut raw = BTreeMap::<String, String>::new();
        let mut remove_reachable = false;
        walk_bilingual_pages(&mut page, &mut app, |index, english, german, app| {
            if remove_reachable {
                assert_permissions_only(english);
            } else {
                assert_eq!(label(english, "repository:apps"), "apps");
                assert_eq!(label(german, "repository:apps"), "apps");
                if index > 0 {
                    assert_eq!(
                        label(english, "repository:apps:continued"),
                        "Details for “apps” continue on this page."
                    );
                    assert_eq!(
                        label(german, "repository:apps:continued"),
                        "Die Angaben zu „apps“ werden auf dieser Seite fortgesetzt."
                    );
                }
                if let Some(remove) = row(german, "remove:apps") {
                    assert!(index > 0 && remove.enabled);
                    remove_reachable = true;
                }
            }
            for (one, other) in english.rows.iter().zip(&german.rows) {
                if let Some((origin, _)) = one.id.rsplit_once(":detail:") {
                    assert_eq!(one.label.as_bytes(), other.label.as_bytes());
                    raw.entry(origin.into()).or_default().push_str(&one.label);
                }
            }
            assert_eq!(app.fields["url-0"].text(), "opaque-{detail}-ä");
            assert_eq!(app.fields["branch-0"].text(), "branch-{value}-ß");
        });
        assert_eq!(raw, expected);
        assert!(remove_reachable);
        assert!(!locations.configuration().exists() && !locations.status_file().exists());
    }

    #[test]
    fn long_configuration_failures_and_branch_drafts_use_bounded_form_rows() {
        use seeddesk_locale::Language;
        fn raw(view: &View, origin: &str) -> String {
            let prefix = format!("{origin}:detail:");
            view.rows
                .iter()
                .filter(|row| row.id.starts_with(&prefix))
                .map(|row| row.label.as_str())
                .collect()
        }
        let (_home, locations, mut page) = page();
        configuration::add(&locations, "file:///srv/apps.git", None).unwrap();
        page.refresh();
        let before = std::fs::read(locations.configuration()).unwrap();
        let branch = "opaque {value} ä".repeat(600);
        press(
            &mut page,
            "add",
            &[("url-0", "file:///srv/second.git"), ("branch-0", &branch)],
        );
        let english = crate::service_locale::in_language(Language::English, || page.view());
        let german = crate::service_locale::in_language(Language::German, || page.view());
        assert_eq!(
            english.notice.as_deref(),
            Some("Git does not accept this branch name.")
        );
        assert_eq!(
            german.notice.as_deref(),
            Some("Git akzeptiert diesen Branch-Namen nicht.")
        );
        assert_eq!(
            raw(&english, "notice-detail:0").as_bytes(),
            branch.as_bytes()
        );
        assert_eq!(
            raw(&german, "notice-detail:0").as_bytes(),
            branch.as_bytes()
        );
        assert_eq!(std::fs::read(locations.configuration()).unwrap(), before);
        let mut app = draw(page_at(None));
        app.fields
            .get_mut("url-0")
            .unwrap()
            .set("file:///srv/second.git");
        app.fields.get_mut("branch-0").unwrap().set(&branch);
        for (language, view) in [(Language::English, english), (Language::German, german)] {
            crate::service_locale::in_language(language, || {
                assert!(app.rebuild_presentation(view, None))
            });
            assert_eq!(app.fields["branch-0"].text().as_bytes(), branch.as_bytes());
        }

        let unknown = "external {detail} ß".repeat(600);
        let malformed =
            serde_json::to_vec(&BTreeMap::from([("schema".into(), 1), (unknown, 1)])).unwrap();
        std::fs::create_dir_all(locations.store()).unwrap();
        seeddesk_atomic_file::write(locations.status_file(), &malformed).unwrap();
        page.notice = None;
        page.refresh();
        let error = page.status.as_ref().unwrap_err().clone();
        for language in [Language::English, Language::German] {
            let view = crate::service_locale::in_language(language, || page.view());
            assert_eq!(raw(&view, "status-unreadable").as_bytes(), error.as_bytes());
            crate::service_locale::in_language(language, || {
                assert!(app.rebuild_presentation(view, None))
            });
        }
        seeddesk_atomic_file::write(locations.configuration(), &malformed).unwrap();
        app.fields.get_mut("branch-0").unwrap().set("main");
        press(
            &mut page,
            "add",
            &[("url-0", "file:///srv/second.git"), ("branch-0", "main")],
        );
        let error = page.configuration.as_ref().unwrap_err().clone();
        let detail = page.notice.as_ref().unwrap().raw_details()[0].clone();
        for language in [Language::English, Language::German] {
            let view = crate::service_locale::in_language(language, || page.view());
            assert_eq!(raw(&view, "unreadable").as_bytes(), error.as_bytes());
            assert_eq!(
                raw(&view, "unreadable:path"),
                locations.configuration().display().to_string()
            );
            assert_eq!(raw(&view, "notice-detail:0").as_bytes(), detail.as_bytes());
            assert!(view.notice.as_ref().unwrap().len() < 4096);
            assert!(view.rows.iter().all(|row| row.label.len() <= 4096));
            crate::service_locale::in_language(language, || {
                assert!(app.rebuild_presentation(view, None))
            });
            assert_eq!(app.fields["url-0"].text(), "file:///srv/second.git");
            assert_eq!(app.fields["branch-0"].text(), "main");
        }
        assert_eq!(std::fs::read(locations.configuration()).unwrap(), malformed);
        assert_eq!(page.added, 0);
    }

    fn asking(
        network: seeddesk_asset_repositories::NetworkCapability,
        hid: &[(u16, u16)],
        app_ipc: &[&str],
        host_access: bool,
    ) -> seeddesk_asset_repositories::AppCapabilities {
        seeddesk_asset_repositories::AppCapabilities {
            network,
            hid: hid
                .iter()
                .map(
                    |&(vendor, product)| seeddesk_asset_repositories::HidDeviceCapability {
                        vendor,
                        product,
                    },
                )
                .collect(),
            app_ipc: app_ipc
                .iter()
                .map(|channel| (*channel).to_owned())
                .collect(),
            host_access,
            ..Default::default()
        }
    }

    fn domains(domains: &[&str]) -> seeddesk_asset_repositories::NetworkCapability {
        seeddesk_asset_repositories::NetworkCapability::Domains {
            domains: domains.iter().map(|domain| (*domain).to_owned()).collect(),
        }
    }

    #[test]
    fn an_app_is_shown_where_its_data_can_leave_despite_its_network_setting() {
        let (_home, locations, mut page) = apps_repo();
        let other = configuration::add(&locations, "file:///srv/sync.git", None)
            .unwrap()
            .name;
        install(
            &locations,
            other.as_str(),
            &commit('d'),
            &[
                (
                    "uploader",
                    "Uploader",
                    r#""capabilities": {"network": {"mode": "internet"}, "app_ipc": ["books"]}"#,
                ),
                (
                    "viewer",
                    "Viewer",
                    r#""capabilities": {"app_ipc": ["books"]}"#,
                ),
            ],
        );
        let first = commit('a');
        let mut voice = asking(domains(&["speech.example"]), &[], &[], false);
        voice.control_desktop = true;
        let profile = profile_of(
            vec![
                app(
                    "ledger",
                    "Ledger",
                    false,
                    asking(
                        seeddesk_asset_repositories::NetworkCapability::None,
                        &[],
                        &["books", "quiet"],
                        false,
                    ),
                ),
                app(
                    "mirror",
                    "Mirror",
                    false,
                    asking(
                        seeddesk_asset_repositories::NetworkCapability::Internet,
                        &[],
                        &["books"],
                        false,
                    ),
                ),
                app("voice", "Voice", false, voice),
            ],
            &[],
        );
        set_status(
            &locations,
            "apps",
            inspected(ready(APPS_URL, &first, &first), &first, profile),
        );
        page.refresh();
        let view = page.view();
        assert_eq!(
            label(&view, "profile:apps:app:ledger:peer:0"),
            "ledger shares the channel “books” with apps that have network access, so data can leave through them: mirror, uploader."
        );
        assert!(row(&view, "profile:apps:app:ledger:peer:1").is_none());
        assert!(row(&view, "profile:apps:app:mirror:peer:0").is_none());
        assert_eq!(
            label(&view, "profile:apps:app:voice:control_network"),
            "The network setting of voice does not hold: with Control Desktop it can send through your other apps."
        );
        assert!(row(&view, "profile:apps:app:ledger:control_network").is_none());
        crate::service_locale::in_language(seeddesk_locale::Language::German, || {
            let view = page.view();
            assert_eq!(
                label(&view, "profile:apps:app:ledger:peer:0"),
                "ledger teilt den Kanal „books“ mit Apps, die Netzwerkzugriff haben, sodass Daten über sie hinausgelangen können: mirror, uploader."
            );
        });
    }

    #[test]
    fn control_desktop_shows_prominent_warnings_on_approval_grant_and_escalation() {
        let (_home, locations, mut page) = apps_repo();
        let first = commit('a');
        let plain_caps = asking(
            seeddesk_asset_repositories::NetworkCapability::None,
            &[],
            &[],
            false,
        );
        let plain_profile = profile_of(vec![app("voice", "Voice", false, plain_caps)], &[]);
        set_status(
            &locations,
            "apps",
            inspected(ready(APPS_URL, &first, &first), &first, plain_profile),
        );
        page.refresh();
        let plain_view = page.view();
        assert!(row(&plain_view, "profile:apps:control_desktop").is_none());
        assert!(row(&plain_view, "profile:apps:app:voice:control_desktop").is_none());

        press(&mut page, &format!("approve:apps:{first}"), &[]);
        let second = commit('b');
        let mut control_caps = asking(
            seeddesk_asset_repositories::NetworkCapability::None,
            &[],
            &[],
            false,
        );
        control_caps.control_desktop = true;
        let control_profile = profile_of(vec![app("voice", "Voice", false, control_caps)], &[]);
        set_status(
            &locations,
            "apps",
            inspected(ready(APPS_URL, &second, &second), &second, control_profile),
        );
        page.refresh();
        let view = page.view();

        let commit_warning = row(&view, "profile:apps:control_desktop").expect("commit warning");
        assert_eq!(commit_warning.kind, seeddesk_control_ui::RowKind::Warning);
        assert!(commit_warning.label.contains("your full access"));
        assert!(commit_warning.label.contains("approve its own updates"));
        assert!(commit_warning.label.contains("outside its sandbox"));
        assert!(commit_warning.label.contains("change your files"));
        assert!(!commit_warning
            .label
            .to_lowercase()
            .contains("administrator"));
        assert!(!commit_warning.label.to_lowercase().contains("root"));

        assert_eq!(
            label(&view, "profile:apps:risk"),
            crate::service_locale::text("repository.risk.control_desktop")
        );

        let app_row = label(&view, "profile:apps:app:voice");
        assert!(app_row.contains(crate::service_locale::text(
            "repository.fact.control_desktop"
        )));

        let grant_warning =
            row(&view, "profile:apps:app:voice:control_desktop").expect("grant warning");
        assert_eq!(grant_warning.kind, seeddesk_control_ui::RowKind::Warning);
        assert!(grant_warning.label.contains("voice"));
        assert!(grant_warning.label.contains("your full access"));

        assert_eq!(
            label(&view, "profile:apps:app:voice:control_network"),
            "The network setting of voice does not hold: with Control Desktop it can send through your other apps."
        );

        let diff_warning =
            row(&view, "diff:apps:app:voice:control_desktop").expect("escalation warning");
        assert_eq!(diff_warning.kind, seeddesk_control_ui::RowKind::Warning);
        assert!(diff_warning.label.contains("voice"));
        assert!(diff_warning.label.contains("approve its own updates"));

        // German uses formal Sie consistently across all three warning rows.
        crate::service_locale::in_language(seeddesk_locale::Language::German, || {
            let de = page.view();
            for id in [
                "profile:apps:control_desktop",
                "profile:apps:app:voice:control_desktop",
                "diff:apps:app:voice:control_desktop",
            ] {
                let r = row(&de, id).unwrap_or_else(|| panic!("missing {id} in German"));
                assert_eq!(r.kind, seeddesk_control_ui::RowKind::Warning);
                assert!(r.label.contains("Warnung:"), "{id}: {}", r.label);
                assert!(
                    r.label.contains("Ihren vollen Zugriff"),
                    "{id}: {}",
                    r.label
                );
            }
        });

        press(&mut page, &format!("approve:apps:{second}"), &[]);
        page.refresh();
        let approved_view = page.view();
        assert_eq!(
            row(&approved_view, "profile:apps:control_desktop")
                .expect("approved commit warning")
                .kind,
            seeddesk_control_ui::RowKind::Warning
        );
        assert_eq!(
            row(&approved_view, "profile:apps:app:voice:control_desktop")
                .expect("approved app grant warning")
                .kind,
            seeddesk_control_ui::RowKind::Warning
        );
    }

    #[test]
    fn an_offered_commit_names_each_usb_device_from_the_system_database() {
        let sha = commit('a');
        let (_home, locations, mut page) = apps_repo();
        let profile = profile_of(
            vec![app(
                "lamp",
                "Lamp",
                false,
                asking(
                    Default::default(),
                    &[(0x4a7e, 0x02c1), (0x4a7e, 0x0bad), (0x9999, 0x0001)],
                    &[],
                    false,
                ),
            )],
            &[],
        );
        set_status(
            &locations,
            "apps",
            inspected(ready(APPS_URL, &sha, &sha), &sha, profile),
        );
        let database = "4a7e  Light Maker\n\t02c1  Busy Lamp\n";
        let shown = super::super::usb_names::with_database(database, || {
            page.refresh();
            label(&page.view(), "profile:apps:app:lamp").to_owned()
        });
        for named in [
            "USB device Light Maker Busy Lamp (4a7e:02c1)",
            "USB device Light Maker (4a7e:0bad)",
            "USB device 9999:0001",
        ] {
            assert!(shown.contains(named), "{named:?} is missing from {shown:?}");
        }
    }

    #[test]
    fn an_offered_commit_shows_its_risk_and_what_each_app_declares() {
        use seeddesk_locale::Language;
        let sha = commit('a');
        let (_home, locations, mut page) = apps_repo();
        let profile = profile_of(
            vec![
                app("notes", "Notes", false, Default::default()),
                app(
                    "fetcher",
                    "Fetcher",
                    true,
                    asking(
                        domains(&["example.org", "api.example.com"]),
                        &[],
                        &[],
                        false,
                    ),
                ),
                app(
                    "shell",
                    "Shell",
                    false,
                    asking(
                        Default::default(),
                        &[(0x046d, 0xc52b)],
                        &["clipboard"],
                        true,
                    ),
                ),
            ],
            &["paper"],
        );
        set_offered(&locations, &mut page, &sha, &sha, profile.clone());
        let view = page.view();
        let warning = row(&view, "profile:apps:warning").unwrap();
        assert_eq!(warning.kind, seeddesk_control_ui::RowKind::Heading);
        assert_eq!(warning.label, "Warning: full access to this computer");
        assert!(label(&view, "profile:apps:risk").starts_with(
            "Highest risk: an app here asks for full, unconfined access to this computer"
        ));
        assert_eq!(
            label(&view, "profile:apps:enforcement"),
            "An app that asks for full access runs outside the sandbox and can do anything you can, whatever else it declares. SeedDesk holds the other apps here to what they declare, and builds no later commit that asks for more until you approve it.",
            "an unconfined app is never described as sandboxed"
        );
        assert_eq!(
            label(&view, "profile:apps:app:fetcher"),
            "fetcher: network access to the domains listed below; runs in the background."
        );
        assert_eq!(
            label(&view, "profile:apps:enforcement:domains"),
            "A domain list limits which names an app may ask to reach, not who finally receives its data: a service at one of those names can pass the data on. The app cannot reach this computer's own addresses or private addresses on your network; services your router forwards from the internet, and other public addresses on your network or VPN, can still be reached.",
            "a domain list is never described as limiting who receives an app's data, nor as keeping every address of this computer's networks out of reach"
        );
        assert_eq!(
            label(&view, "profile:apps:app:fetcher:domains"),
            "Domains fetcher may ask to reach:"
        );
        assert_eq!(
            label(&view, "profile:apps:app:fetcher:domains:detail:0"),
            "api.example.com, example.org"
        );
        assert_eq!(label(&view, "profile:apps:app:notes"), "notes: no network.");
        assert_eq!(
            label(&view, "profile:apps:app:shell"),
            "shell: full, unconfined access to this computer; USB device 046d:c52b; messages with other apps on channel “clipboard”.",
            "unconfined access is not also called offline"
        );
        assert_eq!(label(&view, "profile:apps:themes"), "Themes:");
        assert_eq!(label(&view, "profile:apps:themes:detail:0"), "paper");
        let apps = view
            .rows
            .iter()
            .filter(|row| row.id.starts_with("profile:apps:app:") && !row.id.contains(":domains"))
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            apps,
            [
                "profile:apps:app:fetcher",
                "profile:apps:app:notes",
                "profile:apps:app:shell"
            ],
            "apps are listed by name"
        );
        assert_eq!(approves(&view, "apps").as_deref(), Some(sha.as_str()));

        let german = crate::service_locale::in_language(Language::German, || page.view());
        assert_eq!(
            view.rows
                .iter()
                .map(|row| (&row.id, &row.action_id))
                .collect::<Vec<_>>(),
            german
                .rows
                .iter()
                .map(|row| (&row.id, &row.action_id))
                .collect::<Vec<_>>()
        );
        for (one, other) in view.rows.iter().zip(&german.rows) {
            if one.id.contains(":detail:") {
                assert_eq!(one.label, other.label);
            }
        }
        assert_eq!(
            label(&german, "profile:apps:app:notes"),
            "notes: kein Netzwerk."
        );
        assert_eq!(
            label(&german, "profile:apps:warning"),
            "Warnung: voller Zugriff auf diesen Computer"
        );
        let mut app = draw(page);
        crate::service_locale::in_language(Language::German, || {
            assert!(app.rebuild_presentation(german, None))
        });
        let mut page = page_at(Some(locations.clone()));
        page.refresh();

        press(&mut page, &format!("approve:apps:{sha}"), &[]);
        assert_eq!(page.notice, None);
        let record = approved_record(&locations, "apps").unwrap();
        assert_eq!(
            record,
            profile
                .approval(&sha, &Default::default(), record.approved_unix_ms)
                .unwrap()
        );
        assert_eq!(trust_of(&locations, "apps").1, Some(sha));
    }

    #[test]
    fn a_commit_with_unreadable_manifests_shows_the_problems_and_cannot_be_approved() {
        use seeddesk_asset_repositories::assets::PackageProblem;
        let sha = commit('a');
        let (_home, locations, mut page) = apps_repo();
        let mut profile = offline();
        profile.problems.push(PackageProblem {
            directory: "broken {name}".into(),
            message: "unknown field `network_mode` ä".to_owned(),
        });
        profile.problems.push(PackageProblem {
            directory: format!("a\nb\u{202E}c{}", "x".repeat(70)).into(),
            message: "x\ry\u{2028}z\nw".to_owned(),
        });
        // As an older build may have cached it: a manifest line quoted whole.
        profile.problems.push(PackageProblem {
            directory: "old".into(),
            message: format!("{}Sentence one.", "\u{1}".repeat(1000)),
        });
        set_offered(&locations, &mut page, &sha, &sha, profile);
        let view = page.view();
        assert_eq!(
            label(&view, "profile:apps:problems"),
            "SeedDesk could not read what some packages of this commit ask for, so the commit cannot be approved. The problems follow; the repository's authors can correct them."
        );
        assert_eq!(
            label(&view, "profile:apps:problems:0"),
            "SeedDesk found a problem in this commit. Below: where it is, then what it is."
        );
        assert_eq!(
            label(&view, "profile:apps:problems:0:folder:detail:0"),
            "broken {name}"
        );
        assert_eq!(
            label(&view, "profile:apps:problems:0:detail:0"),
            "unknown field `network_mode` ä"
        );
        assert!(row(&view, "profile:apps:problems:0:detail:1").is_none());
        assert_eq!(
            label(&view, "profile:apps:problems:1"),
            "SeedDesk found a problem in this commit. Below: where it is, then what it is."
        );
        assert_eq!(
            label(&view, "profile:apps:problems:1:folder:detail:0"),
            format!("a\\u{{a}}b\\u{{202e}}c{}…", "x".repeat(48))
        );
        assert_eq!(
            label(&view, "profile:apps:problems:1:detail:0"),
            "x\\u{d}y\\u{2028}z\\u{a}w"
        );
        assert!(row(&view, "profile:apps:problems:1:detail:1").is_none());
        let cut = format!("{}…", "\\u{1}".repeat(818));
        assert_eq!(cut.len(), 4093);
        assert_eq!(label(&view, "profile:apps:problems:2:detail:0"), cut);
        assert!(row(&view, "profile:apps:problems:2:detail:1").is_none());
        assert!(!view
            .rows
            .iter()
            .any(|row| row.label.contains("Sentence one.")));
        assert!(
            row(&view, "profile:apps:risk").is_none(),
            "no risk is summed up from manifests that could not be read"
        );
        assert_eq!(approves(&view, "apps"), None);
        assert!(!row(&view, "approve:apps").unwrap().enabled);
        press(&mut page, &format!("approve:apps:{sha}"), &[]);
        assert_eq!(page.view().notice.as_deref(), Some(STALE_APPROVAL));
        assert_eq!(trust_of(&locations, "apps").1, None);
        assert!(approved_record(&locations, "apps").is_none());
        draw(page);
    }

    #[test]
    fn an_update_shows_what_it_asks_for_beyond_what_was_approved() {
        let (first, second) = (commit('a'), commit('b'));
        let (_home, locations, mut page) = apps_repo();
        let name = RepositoryName::parse("apps").unwrap();
        let before = profile_of(
            vec![
                app("clock", "Clock", false, Default::default()),
                app(
                    "fetcher",
                    "Fetcher",
                    false,
                    asking(domains(&["example.org"]), &[], &[], false),
                ),
                app("old", "Old", false, Default::default()),
            ],
            &["paper"],
        );
        configuration::approve_commit_with_profile(
            &locations,
            &name,
            &first,
            &before,
            &Default::default(),
            1,
        )
        .unwrap();
        let after = profile_of(
            vec![
                app(
                    "clock",
                    "Clock",
                    true,
                    asking(
                        seeddesk_asset_repositories::NetworkCapability::Internet,
                        &[],
                        &[],
                        true,
                    ),
                ),
                app(
                    "fetcher",
                    "Fetcher",
                    false,
                    asking(
                        domains(&["example.org", "cdn.example.net"]),
                        &[(0x1234, 0x00ab)],
                        &[],
                        false,
                    ),
                ),
                app("radio", "Radio", false, Default::default()),
            ],
            &["paper", "night"],
        );
        set_offered(&locations, &mut page, &first, &second, after);
        let view = page.view();
        assert_eq!(
            label(&view, "diff:apps"),
            "This update asks for more than you approved. Look at what it adds before you update:"
        );
        assert_eq!(label(&view, "diff:apps:apps"), "New apps:");
        assert_eq!(label(&view, "diff:apps:apps:detail:0"), "radio");
        assert_eq!(label(&view, "diff:apps:themes"), "New themes:");
        assert_eq!(label(&view, "diff:apps:themes:detail:0"), "night");
        assert_eq!(
            label(&view, "diff:apps:app:clock"),
            "clock now also asks for: access to the internet and your local network, instead of no network; runs in the background; full, unconfined access to this computer."
        );
        assert_eq!(
            label(&view, "diff:apps:app:fetcher"),
            "fetcher now also asks for: more domains, listed below; USB device 1234:00ab."
        );
        assert_eq!(
            label(&view, "diff:apps:app:fetcher:domains"),
            "New domains fetcher may reach:"
        );
        assert_eq!(
            label(&view, "diff:apps:app:fetcher:domains:detail:0"),
            "cdn.example.net"
        );
        assert_eq!(label(&view, "diff:apps:removed"), "No longer included:");
        assert_eq!(label(&view, "diff:apps:removed:detail:0"), "old");
        let at = |id: &str| view.rows.iter().position(|row| row.id == id).unwrap();
        assert!(at("profile:apps:warning") < at("diff:apps"));
        assert_eq!(
            at("diff:apps:removed:detail:0") + 1,
            at("approve:apps"),
            "the changes are right above the button"
        );
        assert_eq!(approves(&view, "apps").as_deref(), Some(second.as_str()));
        draw(page);
    }

    #[test]
    fn a_press_approves_only_what_is_still_offered_and_inspected_when_it_arrives() {
        use seeddesk_asset_repositories::{assets::PackageProblem, HistoryRewritten};
        let (first, second) = (commit('a'), commit('b'));
        let (_home, locations, mut page) = apps_repo();
        let offered = inspected(ready(APPS_URL, &first, &first), &first, offline());
        let mut broken = offline();
        broken.problems.push(PackageProblem {
            directory: "clock".into(),
            message: "unreadable".to_owned(),
        });
        let mut rewritten = offered.clone();
        rewritten.history_rewritten = Some(HistoryRewritten {
            expected: first.clone(),
            found: second.clone(),
            at_unix_ms: 2,
        });
        for changed in [
            inspected(ready(APPS_URL, &first, &first), &first, broken),
            inspected(ready(APPS_URL, &first, &second), &second, offline()),
            ready(APPS_URL, &first, &first),
            inspected(ready(APPS_URL, &first, &first), &second, offline()),
            rewritten,
            inspected(
                ready("file:///srv/other.git", &first, &first),
                &first,
                offline(),
            ),
        ] {
            set_status(&locations, "apps", offered.clone());
            page.refresh();
            assert_eq!(
                approves(&page.view(), "apps").as_deref(),
                Some(first.as_str())
            );
            set_status(&locations, "apps", changed.clone());
            press(&mut page, &format!("approve:apps:{first}"), &[]);
            assert_eq!(
                page.view().notice.as_deref(),
                Some(STALE_APPROVAL),
                "{changed:?}"
            );
            assert_eq!(trust_of(&locations, "apps").1, None);
            assert!(approved_record(&locations, "apps").is_none());
        }
    }

    #[test]
    fn unreadable_approvals_are_shown_and_approve_nothing() {
        let sha = commit('a');
        let (_home, locations, mut page) = apps_repo();
        seeddesk_atomic_file::write(locations.approvals(), "{ typo").unwrap();
        set_offered(&locations, &mut page, &sha, &sha, offline());
        let view = page.view();
        assert_eq!(
            label(&view, "approvals-unreadable"),
            "SeedDesk cannot read the record of what you approved for external repositories, so it approves, builds and updates nothing from them, and their apps do not run, until it can. The following detail explains why; correct or remove the file named below it."
        );
        assert!(label(&view, "approvals-unreadable:detail:0").contains("is not valid"));
        assert_eq!(
            label(&view, "approvals-unreadable:path:detail:0"),
            locations.approvals().display().to_string()
        );
        assert!(row(&view, "profile:apps").is_none());
        assert_eq!(approves(&view, "apps"), None);
        assert!(!row(&view, "approve:apps").unwrap().enabled);
        press(&mut page, &format!("approve:apps:{sha}"), &[]);
        let notice = page.notice.as_ref().unwrap();
        assert!(notice
            .for_language(seeddesk_locale::Language::English)
            .starts_with(
                "Nothing was approved, because SeedDesk cannot read the record of what you approved before."
            ));
        assert!(notice.raw_details()[0].contains("is not valid"));
        assert_eq!(trust_of(&locations, "apps").1, None);
        assert_eq!(
            std::fs::read(locations.approvals()).unwrap(),
            b"{ typo",
            "an unreadable record is never written over"
        );
        draw(page);
    }

    fn themed(digest: Option<&str>) -> seeddesk_asset_repositories::RepositoryRiskProfile {
        let mut profile = profile_of(Vec::new(), &["neon"]);
        profile
            .theme_modules
            .extend(digest.map(|digest| ("neon".to_owned(), digest.repeat(64))));
        profile
    }

    const PROGRAMS: &str = "These themes include programs that draw decorations. Each program needs separate permission to run in a sandbox. It cannot access your files, the network or what you type. Screen access and pointer tracking each need their own permission.";

    #[test]
    fn a_program_is_shown_before_it_can_be_approved() {
        let (sha, newer) = (commit('a'), commit('b'));
        let (_home, locations, mut page) = apps_repo();
        set_offered(&locations, &mut page, &sha, &sha, themed(None));
        let view = page.view();
        assert!(row(&view, "profile:apps:programs").is_none());
        assert!(label(&view, "profile:apps:risk").starts_with("Lowest risk"));
        let silent = format!("approve:apps:{sha}");
        assert_eq!(approves(&view, "apps").as_deref(), Some(sha.as_str()));

        set_offered(&locations, &mut page, &sha, &sha, themed(Some("a")));
        let view = page.view();
        assert_eq!(label(&view, "profile:apps:programs"), PROGRAMS);
        assert_eq!(label(&view, "profile:apps:programs:detail:0"), "neon");
        let risk = label(&view, "profile:apps:risk");
        assert!(
            risk.starts_with("Low risk") && risk.contains("small program"),
            "{risk}"
        );
        let at = |id: &str| view.rows.iter().position(|row| row.id == id).unwrap();
        assert!(at("profile:apps:programs") < at("approve:apps"));

        // The press a page made before it showed the program approves nothing.
        press(&mut page, &silent, &[]);
        assert!(page.notice.is_some());
        assert_eq!(trust_of(&locations, "apps").1, None);
        let action = row(&page.view(), "approve:apps")
            .unwrap()
            .action_id
            .clone()
            .unwrap();
        assert_eq!(action, format!("approve-programs:apps:{sha}"));
        press(&mut page, &action, &[]);
        assert_eq!(page.notice, None);
        assert_eq!(
            approved_record(&locations, "apps").unwrap().theme_modules,
            themed(Some("a")).theme_modules
        );

        for (digest, changed) in [("a", false), ("c", true)] {
            set_offered(&locations, &mut page, &sha, &newer, themed(Some(digest)));
            let view = page.view();
            let diff = label(&view, "diff:apps");
            assert_eq!(
                diff.starts_with("This update asks for more than you approved."),
                changed,
                "{diff}"
            );
            assert_eq!(row(&view, "diff:apps:programs").is_some(), changed);
            if changed {
                assert_eq!(label(&view, "diff:apps:programs:detail:0"), "neon");
            }
        }
        draw(page);
    }

    /// Guards that an unreadable theme-program list reports the file error rather than a 'program
    /// not shown' notice, while still allowing program-free commits.
    #[test]
    fn an_unreadable_list_of_programs_says_so_and_approves_none() {
        let sha = commit('a');
        let (_home, locations, mut page) = apps_repo();
        let name = RepositoryName::parse("apps").unwrap();
        assert!(configuration::approve_commit_with_profile(
            &locations,
            &name,
            &sha,
            &themed(Some("a")),
            &Default::default(),
            1
        )
        .unwrap());
        set_offered(&locations, &mut page, &sha, &sha, themed(Some("a")));
        let shown = page.view();
        assert!(row(&shown, "programs-unreadable").is_none());
        assert_eq!(approves(&shown, "apps"), None);
        seeddesk_atomic_file::write(locations.theme_modules(), "{ typo").unwrap();
        page.refresh();
        let view = page.view();
        assert_eq!(
            label(&view, "programs-unreadable"),
            "SeedDesk cannot read the list of theme programs you approved for external repositories. Until it can, no such program runs, themes that bring one are not installed, and no commit that brings one can be approved. The following detail explains why. Move the file named below it away, then approve the commits again."
        );
        assert!(label(&view, "programs-unreadable:detail:0").contains("is not valid"));
        assert_eq!(
            label(&view, "programs-unreadable:path:detail:0"),
            locations.theme_modules().display().to_string()
        );
        assert_eq!(
            label(&view, "approval:apps"),
            label(&shown, "approval:apps")
        );
        press(&mut page, &format!("approve-programs:apps:{sha}"), &[]);
        let notice = page.notice.as_ref().unwrap();
        assert!(notice
            .for_language(seeddesk_locale::Language::English)
            .starts_with("Nothing was approved, because SeedDesk cannot read the list of theme programs you approved before."));
        let newer = commit('b');
        for (digest, offered) in [(Some("c"), None), (None, Some(newer.clone()))] {
            set_offered(&locations, &mut page, &sha, &newer, themed(digest));
            assert_eq!(approves(&page.view(), "apps"), offered);
        }
        set_offered(&locations, &mut page, &sha, &newer, themed(Some("a")));
        let view = page.view();
        assert!(row(&view, "diff:apps").is_some());
        assert!(row(&view, "diff:apps:programs").is_none());
        // Moved away: the approved commit is offered again, as nothing names
        // its program as approved.
        std::fs::remove_file(locations.theme_modules()).unwrap();
        set_offered(&locations, &mut page, &sha, &sha, themed(Some("a")));
        let view = page.view();
        assert!(row(&view, "programs-unreadable").is_none());
        assert_eq!(
            row(&view, "approve:apps").unwrap().action_id,
            Some(format!("approve-programs:apps:{sha}"))
        );
        assert!(label(&view, "approval:apps")
            .contains("SeedDesk has no record of you approving that program"));
    }

    #[test]
    fn an_approval_made_without_seeing_a_program_is_offered_again() {
        let sha = commit('a');
        let (_home, locations, mut page) = apps_repo();
        let name = RepositoryName::parse("apps").unwrap();
        configuration::approve_commit_with_profile(
            &locations,
            &name,
            &sha,
            &themed(None),
            &Default::default(),
            1,
        )
        .unwrap();
        set_offered(&locations, &mut page, &sha, &sha, themed(Some("a")));
        let view = page.view();
        assert_eq!(
            label(&view, "approval:apps"),
            format!("Some themes of commit {sha}, which you approved, bring a small program, and SeedDesk has no record of you approving that program. No such program runs, and themes that bring one are not installed, until you look at that below and approve the commit again.")
        );
        assert_eq!(label(&view, "profile:apps:programs"), PROGRAMS);
        let button = row(&view, "approve:apps").unwrap();
        assert_eq!(button.label, "Approve commit aaaaaaaaaa again");
        assert!(button.enabled);
        let action = button.action_id.clone().unwrap();
        press(&mut page, &action, &[]);
        assert_eq!(page.notice, None);
        assert_eq!(
            approved_record(&locations, "apps").unwrap().theme_modules,
            themed(Some("a")).theme_modules
        );
        let view = page.view();
        assert!(!row(&view, "approve:apps").unwrap().enabled);
        assert!(label(&view, "approval:apps").contains("stay at that commit"));
        draw(page);
    }

    #[test]
    fn reviewing_and_updating_a_repository_never_grants_theme_permissions() {
        use seeddesk_asset_repositories::capabilities::{ThemePermission::*, ThemePermissions};
        let (sha, newer) = (commit('a'), commit('b'));
        let (_home, locations, mut page) = apps_repo();
        let name = RepositoryName::parse("apps").unwrap();
        let mut profile = profile_of(Vec::new(), &["neon", "dusk"]);
        profile.theme_effects.insert("neon".into());
        profile.theme_permissions.insert(
            "neon".into(),
            ThemePermissions([ReadScreen, ReadPointer, DrawOverlay].into()),
        );
        // An ordinary desktop effect can request access without a shader.
        profile
            .theme_permissions
            .insert("dusk".into(), ThemePermissions([ReactToWindows].into()));
        set_offered(&locations, &mut page, &sha, &sha, profile.clone());
        let view = page.view();
        let screen = "profile:apps:request:0:ReadScreen";
        let pointer = "profile:apps:request:0:ReadPointer";
        let boundary = "profile:apps:request:1:ReactToWindows";
        let at = |id: &str| view.rows.iter().position(|row| row.id == id).unwrap();
        assert!(at("profile:apps:themes") < at("profile:apps:requests"));
        for (id, theme, right) in [
            (screen, "neon", "Read screen pixels"),
            (pointer, "neon", "Follow the pointer"),
            (
                "profile:apps:request:0:DrawOverlay",
                "neon",
                "Draw decorations",
            ),
            (boundary, "dusk", "React to window outlines"),
        ] {
            let line = row(&view, id).unwrap();
            assert_eq!(line.kind, seeddesk_control_ui::RowKind::Text);
            assert!(line.action_id.is_none() && !line.enabled);
            assert!(line.label.contains(theme) && line.label.contains(right));
            assert!(at(id) < at("approve:apps"));
        }
        crate::service_locale::in_language(seeddesk_locale::Language::German, || {
            let german = page.view();
            assert!(label(&german, pointer).contains("Bewegung des Zeigers"));
            assert!(label(&german, boundary).contains("Umrisse"));
            assert_eq!(
                at(screen),
                german.rows.iter().position(|r| r.id == screen).unwrap()
            );
        });
        let old = format!("sight-offer:apps:{sha}:neon");
        assert!(row(&view, &old).is_none());
        press(&mut page, &old, &[]);
        press(&mut page, &format!("approve:apps:{sha}"), &[]);
        assert_eq!(page.notice, None);
        assert!(approved_record(&locations, "apps")
            .unwrap()
            .theme_sight
            .is_empty());
        assert!(row(&page.view(), screen).is_some());
        assert!(row(&page.view(), "sight:apps:neon").is_none());
        press(&mut page, "sight:apps:neon", &[]);
        assert!(!locations.theme_sight().exists());
        assert!(!locations.theme_permissions().exists());

        // Simulate an old version having recorded an answer. Updating the
        // repository cannot apply that answer to the new commit.
        approvals::set_theme_sight(&locations, &name, "neon", true).unwrap();
        assert!(approved_record(&locations, "apps")
            .unwrap()
            .theme_sight
            .contains("neon"));
        profile
            .theme_permissions
            .get_mut("dusk")
            .unwrap()
            .0
            .insert(DeformWindows);
        set_offered(&locations, &mut page, &sha, &newer, profile);
        let view = page.view();
        assert!(row(&view, "profile:apps:request:1:DeformWindows").is_some());
        assert!(label(&view, "diff:apps").contains("app permissions"));
        press(&mut page, &format!("approve:apps:{sha}"), &[]);
        assert_eq!(approved_record(&locations, "apps").unwrap().commit, sha);
        press(&mut page, &format!("approve:apps:{newer}"), &[]);
        assert_eq!(page.notice, None);
        let record = approved_record(&locations, "apps").unwrap();
        assert_eq!(record.commit, newer);
        assert!(record.theme_sight.is_empty());
        assert!(!locations.theme_permissions().exists());
        draw(page);
    }

    #[test]
    fn the_kind_of_a_repository_says_what_it_means_for_programs() {
        use seeddesk_ui::appearance::theme::{
            BundleWasmModule, ThemeBundleSpec, WasmDecorationLayer, WasmOriginPolicy, BUNDLE_SCHEMA,
        };
        let sha = commit('a');
        let (_home, locations, mut page) = page();
        let about = |page: &AssetRepositories| label(&page.view(), "add-trust:programs").to_owned();
        assert!(about(&page).contains("only after you approve"));
        press(&mut page, "add-trust:co_dev", &[]);
        assert!(about(&page).contains("needs your permission"));

        configuration::add_with_trust(&locations, APPS_URL, None, RepositoryTrust::CoDev).unwrap();
        page.refresh();
        assert!(row(&page.view(), "trust-programs:apps").is_none());
        let mut entry = repo_theme("apps", "neon", "Original", &sha);
        entry.theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: Vec::new(),
            materials: Vec::new(),
            wasm: Some(BundleWasmModule {
                path: "module.wasm".into(),
                sha256: "a".repeat(64),
                max_fuel_per_frame: 500_000,
                max_memory_bytes: 65_536,
                origin: WasmOriginPolicy::HermeticSourceBuild {
                    source_manifest: "module/Cargo.toml".into(),
                    toolchain_pin: "1.95.0".into(),
                    source_sha256: "0".repeat(64),
                },
                uses_pointer: false,
                deforms_windows: false,
                chrome_slots: Vec::new(),
                links_controls: false,
                allowed_layers: vec![WasmDecorationLayer::Background],
            }),
            accent: None,
            background_image: None,
            fonts: seeddesk_ui::appearance::theme::BundleFonts::default(),
        });
        write_catalogue(&locations, vec![entry]);
        page.refresh();
        let shown = label(&page.view(), "trust-programs:apps").to_owned();
        assert!(shown.contains("no such program runs until you are shown it here"));
        assert!(shown.contains("installed themes that bring one are removed"));
        assert!(shown.contains("draws as Original"));

        set_offered(&locations, &mut page, &sha, &sha, themed(Some("a")));
        press(&mut page, "trust:apps:external", &[]);
        assert_eq!(trust_of(&locations, "apps").1, Some(sha));
        assert!(approved_record(&locations, "apps")
            .unwrap()
            .theme_modules
            .is_empty());
        let view = page.view();
        assert!(row(&view, "trust-programs:apps").is_none());
        assert_eq!(label(&view, "profile:apps:programs"), PROGRAMS);
        assert!(row(&view, "approve:apps").unwrap().enabled);
        draw(page);
    }

    #[test]
    fn an_approval_without_a_record_is_offered_again() {
        let sha = commit('a');
        let (_home, locations, mut page) = apps_repo();
        let name = RepositoryName::parse("apps").unwrap();
        configuration::approve_commit(&locations, &name, &sha).unwrap();
        set_offered(&locations, &mut page, &sha, &sha, offline());
        let view = page.view();
        assert_eq!(
            label(&view, "approval:apps"),
            "You approved commit aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa, but SeedDesk has no record of what it asks for, so it builds and updates nothing from this repository, and its apps do not run, until you look at that below and approve it again."
        );
        assert_eq!(
            label(&view, "approve:apps"),
            "Approve commit aaaaaaaaaa again"
        );
        assert_eq!(label(&view, "profile:apps:app:clock"), "clock: no network.");
        assert_eq!(approves(&view, "apps").as_deref(), Some(sha.as_str()));
        press(&mut page, &format!("approve:apps:{sha}"), &[]);
        assert_eq!(page.notice, None);
        assert_eq!(approved_record(&locations, "apps").unwrap().commit, sha);
        let view = page.view();
        assert_eq!(
            label(&view, "approval:apps"),
            "You approved commit aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa. Its apps and themes stay at that commit until you choose to update."
        );
        assert_eq!(approves(&view, "apps"), None);

        // With the Mutator's profile gone, the record still says what the
        // approved commit asks for, naming apps by their identifiers.
        set_status(&locations, "apps", ready(APPS_URL, &sha, &sha));
        page.refresh();
        assert_eq!(
            label(&page.view(), "profile:apps:app:clock"),
            "clock: no network."
        );

        let second = commit('b');
        approvals::clear(&locations, &name).unwrap();
        set_offered(&locations, &mut page, &sha, &second, offline());
        assert_eq!(
            label(&page.view(), "diff:apps"),
            "SeedDesk has no record of what you approved before, so it cannot say what this update adds. Look at everything it asks for above."
        );
        draw(page);
    }

    #[test]
    fn the_largest_declarations_fit_form_rows_in_every_language() {
        use seeddesk_asset_repositories::capabilities::{
            MAX_APP_ID_BYTES, MAX_APP_TITLE_BYTES, MAX_CAPABILITY_APP_IPC,
            MAX_CAPABILITY_APP_IPC_BYTES, MAX_CAPABILITY_HID_DEVICES,
            MAX_CAPABILITY_NETWORK_DOMAINS,
        };
        let title = "ä".repeat(MAX_APP_TITLE_BYTES / 2);
        let hid = (1..=MAX_CAPABILITY_HID_DEVICES as u16)
            .map(|index| (0xff00 + index, 0xffe0 + index))
            .collect::<Vec<_>>();
        let ipc = (0..MAX_CAPABILITY_APP_IPC)
            .map(|index| format!("{index}{}", "c".repeat(MAX_CAPABILITY_APP_IPC_BYTES - 1)))
            .collect::<Vec<_>>();
        let ipc = ipc.iter().map(String::as_str).collect::<Vec<_>>();
        let hosts = (0..MAX_CAPABILITY_NETWORK_DOMAINS)
            .map(|index| format!("{}.d{index:02}.example", "h".repeat(60)))
            .collect::<Vec<_>>();
        let hosts = hosts.iter().map(String::as_str).collect::<Vec<_>>();
        let mut capabilities = asking(domains(&hosts), &hid, &ipc, false);
        capabilities.midi = true;
        capabilities.recording = true;
        capabilities.keyring = true;
        capabilities.mutator_attention = true;
        capabilities.control_desktop = true;
        let largest = profile_of(vec![app("big", &title, true, capabilities.clone())], &[]);
        let networked = (0..64)
            .map(|index| channel_peers::NetworkedApp {
                repository: "other".to_owned(),
                id: format!("{index:02}{}", "p".repeat(MAX_APP_ID_BYTES - 2)),
                channels: ipc.iter().map(|channel| (*channel).to_owned()).collect(),
            })
            .collect::<Vec<_>>();
        capabilities.host_access = true;
        let unconfined = profile_of(vec![app("big", &title, true, capabilities)], &[]);
        let record = profile_of(vec![app("big", &title, false, Default::default())], &[])
            .approval(&"a".repeat(40), &Default::default(), 1)
            .unwrap();
        for language in seeddesk_locale::Language::ALL {
            crate::service_locale::in_language(language, || {
                let mut rows = Vec::new();
                for shown in [&largest, &unconfined] {
                    profile::profile_rows(
                        &mut rows,
                        "profile:r",
                        String::new(),
                        &Shown::of_profile(shown),
                        "r",
                        &networked,
                    );
                    profile::diff_rows(&mut rows, "diff:r", Some(&record), true, shown);
                }
                assert!(rows.len() < MAX_LIST_ROWS, "{language:?}");
                for row in &rows {
                    assert!(
                        row.label.len() <= MAX_RAW_ROW_BYTES,
                        "{language:?} {}",
                        row.id
                    );
                }
                let app = rows
                    .iter()
                    .find(|row| row.id == "profile:r:app:big")
                    .unwrap();
                assert!(app.label.starts_with("big"), "{language:?}: {}", app.label);
                let title_row = rows
                    .iter()
                    .find(|row| row.id == "profile:r:app:big:title:detail:0")
                    .unwrap();
                assert_eq!(title_row.label, title, "{language:?}");
                assert_eq!(title_row.indent, 1, "{language:?}");
            });
        }
    }

    fn install(locations: &Locations, name: &str, commit: &str, apps: &[(&str, &str, &str)]) {
        let name = RepositoryName::parse(name).unwrap();
        let kept = "0123456789abcdef";
        let mut installed = Installation::default();
        let mut catalogued = Vec::new();
        for (identifier, title, asks) in apps {
            installed.applications.insert(
                (*identifier).to_owned(),
                installed_app(*title, commit, Some(commit.to_owned()), true),
            );
            catalogued.push(format!(
                r#"{{"id": "{identifier}", "title": "{title}", {asks}}}"#
            ));
        }
        let directory = installation::builds(locations, &name).join(kept);
        std::fs::create_dir_all(&directory).unwrap();
        seeddesk_atomic_file::write(
            directory.join("catalog.json"),
            format!(
                r#"{{"schema": 12, "build_id": "{commit}", "applications": [{}]}}"#,
                catalogued.join(", ")
            ),
        )
        .unwrap();
        write_installation(locations, &name, &mut installed);
    }

    #[test]
    fn installed_apps_are_said_to_run_only_within_what_was_approved() {
        let (first, second, third) = (commit('a'), commit('b'), commit('c'));
        let (_home, locations, mut page) = apps_repo();
        let name = RepositoryName::parse("apps").unwrap();
        let fetcher = |network| {
            profile_of(
                vec![app(
                    "fetcher",
                    "Fetcher",
                    false,
                    asking(network, &[], &[], false),
                )],
                &[],
            )
        };
        let reaching = fetcher(domains(&["example.org"]));
        install(
            &locations,
            "apps",
            &first,
            &[(
                "fetcher",
                "Fetcher",
                r#""capabilities": {"network": {"mode": "domains", "domains": ["example.org"]}}"#,
            )],
        );

        set_offered(&locations, &mut page, &first, &first, reaching.clone());
        assert_eq!(
            label(&page.view(), "approval:apps"),
            format!("SeedDesk keeps the apps it installed from this repository before. Once you approve a commit, those of them it allows run again until that commit is built. Its newest commit is {first}. Approve it only if you trust the people who wrote it.")
        );

        configuration::approve_commit_with_profile(
            &locations,
            &name,
            &first,
            &reaching,
            &Default::default(),
            1,
        )
        .unwrap();
        page.refresh();
        let view = page.view();
        assert_eq!(
            label(&view, "approval:apps"),
            format!("You approved commit {first}. Its apps and themes stay at that commit until you choose to update.")
        );
        assert!(!view.rows.iter().any(|row| row.id.starts_with("installed:")));

        configuration::approve_commit_with_profile(
            &locations,
            &name,
            &second,
            &reaching,
            &Default::default(),
            2,
        )
        .unwrap();
        page.refresh();
        assert_eq!(
            label(&page.view(), &format!("installed:apps:{first}")),
            format!("The apps installed from commit {first} keep running until commit {second} is built.")
        );

        configuration::approve_commit_with_profile(
            &locations,
            &name,
            &third,
            &fetcher(seeddesk_asset_repositories::NetworkCapability::None),
            &Default::default(),
            3,
        )
        .unwrap();
        page.refresh();
        assert_eq!(
            label(&page.view(), &format!("installed:apps:{first}")),
            format!(
                "The apps installed from commit {first} do not run until commit {third} is built."
            )
        );
        draw(page);
    }

    #[test]
    fn an_approved_build_asking_for_more_than_was_approved_is_said_not_to_run() {
        let first = commit('a');
        let (_home, locations, mut page) = apps_repo();
        let name = RepositoryName::parse("apps").unwrap();
        let reaching = profile_of(
            vec![app(
                "fetcher",
                "Fetcher",
                false,
                asking(domains(&["example.org"]), &[], &[], false),
            )],
            &[],
        );
        set_offered(&locations, &mut page, &first, &first, reaching.clone());
        configuration::approve_commit_with_profile(
            &locations,
            &name,
            &first,
            &reaching,
            &Default::default(),
            1,
        )
        .unwrap();
        let exceeds = "installed-exceeds:apps";

        install(
            &locations,
            "apps",
            &first,
            &[(
                "fetcher",
                "Fetcher",
                r#""capabilities": {"network": {"mode": "domains", "domains": ["example.org"]}, "host_access": true}"#,
            )],
        );
        page.refresh();
        assert_eq!(
            label(&page.view(), exceeds),
            format!("The apps built from commit {first} ask for more than you approved, so SeedDesk does not run them. Remove this repository unless you know why its build differs from the commit you approved.")
        );

        install(
            &locations,
            "apps",
            &first,
            &[(
                "fetcher",
                "Fetcher",
                r#""capabilities": {"network": {"mode": "domains", "domains": ["example.org"]}}"#,
            )],
        );
        page.refresh();
        let view = page.view();
        assert!(row(&view, exceeds).is_none());
        assert!(!view.rows.iter().any(|row| row.id.starts_with("installed")));
        draw(page);
    }

    #[test]
    fn a_commit_offered_that_changed_while_the_page_was_open_is_pointed_out() {
        let (first, second) = (commit('a'), commit('b'));
        let (_home, locations, mut page) = apps_repo();
        set_offered(&locations, &mut page, &first, &first, offline());
        assert!(row(&page.view(), "offer-changed:apps").is_none());
        assert_eq!(
            approves(&page.view(), "apps").as_deref(),
            Some(first.as_str())
        );

        set_offered(&locations, &mut page, &first, &second, offline());
        assert_eq!(
            label(&page.view(), "offer-changed:apps"),
            format!("While this page was open, the commit offered here changed from {first} to {second}.")
        );
        page.refresh();
        assert!(
            row(&page.view(), "offer-changed:apps").is_some(),
            "the note stays while the newer commit is offered"
        );

        let mut later = page_at(Some(locations.clone()));
        later.refresh();
        assert!(row(&later.view(), "offer-changed:apps").is_none());
        draw(page);
    }

    #[test]
    fn an_app_without_a_window_is_shown_as_one() {
        let (first, second) = (commit('a'), commit('b'));
        let (_home, locations, mut page) = apps_repo();
        let name = RepositoryName::parse("apps").unwrap();
        configuration::approve_commit_with_profile(
            &locations,
            &name,
            &first,
            &offline(),
            &Default::default(),
            1,
        )
        .unwrap();
        let mut windowless = app("clock", "Clock", false, Default::default());
        windowless.noninteractive = true;
        set_offered(
            &locations,
            &mut page,
            &first,
            &second,
            profile_of(vec![windowless], &[]),
        );
        let view = page.view();
        assert_eq!(
            label(&view, "profile:apps:app:clock"),
            "clock: no network; has no window and no Start entry; it only runs in the background."
        );
        assert_eq!(
            label(&view, "diff:apps:app:clock"),
            "clock now also asks for: has no window and no Start entry; it only runs in the background."
        );
        draw(page);
    }

    /// Every text field in the records that feed `description_rows`, taken
    /// apart field by field without `..` so any added field fails to compile
    /// until weighed here.
    fn summary_texts<'a>(
        entry: &'a mut RepositoryEntry,
        known: &'a mut RepositoryStatus,
        installed: &'a mut Installation,
    ) -> Vec<(&'static str, &'a mut String)> {
        use seeddesk_asset_repositories::{
            assets::PackageProblem,
            capabilities::{AppRiskProfile, RepositoryRiskProfile},
            installation::{InstalledApplication, RefusedChange},
            status::{HistoryRewritten, Report},
        };
        let mut texts = Vec::new();
        let RepositoryEntry {
            name: _,
            url,
            branch,
            trust: _,
            approved_commit,
        } = entry;
        texts.push(("entry.url", url));
        if let Some(branch) = branch {
            texts.push(("entry.branch", branch));
        }
        if let Some(commit) = approved_commit {
            texts.push(("entry.approved_commit", commit));
        }

        let RepositoryStatus {
            url,
            branch,
            state: _,
            message,
            detail,
            updated_unix_ms: _,
            fetched_unix_ms: _,
            head,
            upstream,
            reports,
            history_rewritten,
            candidate_profile,
        } = known;
        texts.push(("status.url", url));
        if let Some(branch) = branch {
            texts.push(("status.branch", branch));
        }
        if let Some(message) = message {
            texts.push(("status.message", message));
        }
        if let Some(detail) = detail {
            texts.push(("status.detail", detail));
        }
        if let Some(head) = head {
            texts.push(("status.head", head));
        }
        if let Some(upstream) = upstream {
            texts.push(("status.upstream", upstream));
        }
        for Report {
            failed: _,
            message,
            detail,
            at_unix_ms: _,
        } in reports.values_mut()
        {
            texts.push(("status.report.message", message));
            if let Some(detail) = detail {
                texts.push(("status.report.detail", detail));
            }
        }
        if let Some(HistoryRewritten {
            expected,
            found,
            at_unix_ms: _,
        }) = history_rewritten
        {
            texts.push(("status.history_rewritten.expected", expected));
            texts.push(("status.history_rewritten.found", found));
        }
        if let Some(CandidateProfile { commit, profile }) = candidate_profile {
            texts.push(("status.candidate_profile.commit", commit));
            let RepositoryRiskProfile {
                highest_risk: _,
                apps,
                themes,
                theme_permissions: _,
                theme_modules,
                theme_effects: _,
                problems,
            } = profile;
            for AppRiskProfile {
                id,
                title,
                risk_level: _,
                background: _,
                noninteractive: _,
                capabilities: _,
                facts: _,
            } in apps.values_mut()
            {
                texts.push(("status.candidate_profile.app.id", id));
                texts.push(("status.candidate_profile.app.title", title));
            }
            for theme in themes {
                texts.push(("status.candidate_profile.theme", theme));
            }
            for digest in theme_modules.values_mut() {
                texts.push(("status.candidate_profile.theme_module", digest));
            }
            for PackageProblem {
                directory: _,
                message,
            } in problems
            {
                texts.push(("status.candidate_profile.problem.message", message));
            }
        }

        let Installation {
            applications,
            removed,
            removed_inputs,
            refused,
        } = installed;
        for InstalledApplication {
            title,
            build,
            build_inputs,
            kept,
            installed,
            installed_inputs,
            offered: _,
        } in applications.values_mut()
        {
            texts.push(("installation.app.title", title));
            texts.push(("installation.app.build", build));
            if let Some(inputs) = build_inputs {
                texts.push(("installation.app.build_inputs", inputs));
            }
            texts.push(("installation.app.kept", kept));
            if let Some(commit) = installed {
                texts.push(("installation.app.installed", commit));
            }
            if let Some(inputs) = installed_inputs {
                texts.push(("installation.app.installed_inputs", inputs));
            }
        }
        for build in removed.values_mut() {
            texts.push(("installation.removed", build));
        }
        for input in removed_inputs.values_mut() {
            texts.push(("installation.removed_inputs", input));
        }
        for RefusedChange {
            change,
            at_unix_ms: _,
            message,
            detail,
        } in refused.values_mut()
        {
            texts.push(("installation.refused.change", change));
            texts.push(("installation.refused.message", message));
            if let Some(detail) = detail {
                texts.push(("installation.refused.detail", detail));
            }
        }
        texts
    }

    #[test]
    fn the_summary_admits_no_outside_text_unchecked() {
        use seeddesk_asset_repositories::{
            assets::PackageProblem, installation::RefusedChange, status::HistoryRewritten,
        };
        let marker = "x”. MARK y";
        let base_case = |state: CloneState, entry_branch: bool, offered: bool| {
            let entry = RepositoryEntry {
                name: RepositoryName::parse("apps").unwrap(),
                url: "word".to_owned(),
                branch: entry_branch.then(|| "word".to_owned()),
                trust: RepositoryTrust::External,
                approved_commit: Some("word".to_owned()),
            };
            let mut known = RepositoryStatus::new("word", state, 1);
            known.branch = Some("word".to_owned());
            known.message = Some("word".to_owned());
            known.detail = Some("word".to_owned());
            known.head = Some("word".to_owned());
            known.upstream = Some("word".to_owned());
            known.report("build", true, "word", Some("word"), 2);
            known.report("themes", false, "word", Some("word"), 2);
            known.history_rewritten = Some(HistoryRewritten {
                expected: "word".to_owned(),
                found: "word".to_owned(),
                at_unix_ms: 2,
            });
            let mut profile = profile_of(
                vec![app("word", "word", false, Default::default())],
                &["word"],
            );
            profile
                .theme_modules
                .insert("word".to_owned(), "word".to_owned());
            profile.problems.push(PackageProblem {
                directory: "word".into(),
                message: "word".to_owned(),
            });
            known.candidate_profile = Some(CandidateProfile {
                commit: "word".to_owned(),
                profile,
            });
            let mut installed = Installation::default();
            let mut app_entry = installed_app("word", "word", Some("word".to_owned()), offered);
            app_entry.build_inputs = Some("word".to_owned());
            app_entry.installed_inputs = Some("word".to_owned());
            installed.applications.insert("word".to_owned(), app_entry);
            installed
                .removed
                .insert("old".to_owned(), "word".to_owned());
            installed
                .removed_inputs
                .insert("old".to_owned(), "word".to_owned());
            installed.refused.insert(
                "word".to_owned(),
                RefusedChange {
                    change: "word".to_owned(),
                    at_unix_ms: 2,
                    message: "word".to_owned(),
                    detail: Some("word".to_owned()),
                },
            );
            (entry, known, installed)
        };

        // Control 1: Ready without reports stays one unindented row.
        let (entry, mut known, installed) = base_case(CloneState::Ready, false, true);
        known.reports.clear();
        let control_one = description_rows(&entry, Some(&known), Some(&installed));
        assert_eq!(control_one.len(), 1, "{control_one:?}");
        assert_eq!(control_one[0].indent, 0);

        // Control 2: a marked branch forces labelled indented detail rows.
        let (entry, mut known, installed) = base_case(CloneState::Ready, false, true);
        known.branch = Some(marker.to_owned());
        let control_two = description_rows(&entry, Some(&known), Some(&installed));
        let branch_row = control_two
            .iter()
            .find(|row| row.id == "state:apps:branch:detail:0")
            .expect("marked branch moves into state:apps:branch:detail:0");
        assert_eq!(branch_row.label, marker);
        assert_eq!(branch_row.indent, 1);

        let states = [
            CloneState::Cloning,
            CloneState::Ready,
            CloneState::CloneFailed,
            CloneState::FetchFailed,
            CloneState::Retiring,
        ];
        for state in states {
            // Exhaustive match so a newly added CloneState fails to compile here.
            match state {
                CloneState::Cloning
                | CloneState::Ready
                | CloneState::CloneFailed
                | CloneState::FetchFailed
                | CloneState::Retiring => {}
            }
            for entry_branch in [false, true] {
                for offered in [false, true] {
                    let (mut probe_entry, mut probe_known, mut probe_installed) =
                        base_case(state, entry_branch, offered);
                    let count =
                        summary_texts(&mut probe_entry, &mut probe_known, &mut probe_installed)
                            .len();
                    for index in 0..count {
                        let (mut entry, mut known, mut installed) =
                            base_case(state, entry_branch, offered);
                        let field = {
                            let mut texts = summary_texts(&mut entry, &mut known, &mut installed);
                            let (field, slot) = &mut texts[index];
                            **slot = marker.to_owned();
                            *field
                        };
                        if field == "entry.url" {
                            known.url = entry.url.clone();
                        }
                        let rows = description_rows(&entry, Some(&known), Some(&installed));
                        for row in &rows {
                            let is_detail = row.id.contains(":detail:");
                            if row.label.contains("MARK") {
                                assert!(
                                    is_detail,
                                    "{state:?} branch={entry_branch} offered={offered} {field}: {} carried MARK: {}",
                                    row.id, row.label
                                );
                            }
                            assert_eq!(
                                row.indent,
                                u8::from(is_detail),
                                "{state:?} branch={entry_branch} offered={offered} {field}: {} indent",
                                row.id
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn apps_are_named_by_identifier_and_distinct_titles_get_their_own_rows() {
        use seeddesk_locale::Language;
        let (first, second) = (commit('a'), commit('b'));
        let (_home, locations, mut page) = apps_repo();
        let name = RepositoryName::parse("apps").unwrap();
        let foreign_title = "Sync. “MARK” here: x";
        let candidate = profile_of(
            vec![
                app("notes-sync", "Notes Sync", false, Default::default()),
                app(
                    "keeps-every-note-on-this-computer",
                    "Keeps every note on this computer",
                    false,
                    Default::default(),
                ),
                app(
                    "sync",
                    foreign_title,
                    false,
                    asking(
                        seeddesk_asset_repositories::NetworkCapability::Internet,
                        &[],
                        &[],
                        false,
                    ),
                ),
                app(
                    "memo",
                    "メモ",
                    false,
                    asking(
                        seeddesk_asset_repositories::NetworkCapability::Internet,
                        &[],
                        &[],
                        false,
                    ),
                ),
            ],
            &[],
        );
        set_offered(&locations, &mut page, &first, &first, candidate.clone());
        let view = page.view();
        assert_eq!(
            label(&view, "profile:apps:app:notes-sync"),
            "notes-sync: no network."
        );
        assert!(row(&view, "profile:apps:app:notes-sync:title").is_none());
        assert!(row(&view, "profile:apps:app:notes-sync:title:detail:0").is_none());
        assert!(!view
            .rows
            .iter()
            .any(|row| row.label.contains("Keeps every note on this computer")));
        assert!(
            label(&view, "profile:apps:app:sync").starts_with("sync: "),
            "{}",
            label(&view, "profile:apps:app:sync")
        );
        let sync_title_label = row(&view, "profile:apps:app:sync:title").unwrap();
        assert_eq!(sync_title_label.label, "The app sync calls itself:");
        assert_eq!(sync_title_label.indent, 0);
        let sync_title_value = row(&view, "profile:apps:app:sync:title:detail:0").unwrap();
        assert_eq!(sync_title_value.label, foreign_title);
        assert_eq!(sync_title_value.indent, 1);
        assert_eq!(
            label(&view, "profile:apps:app:memo:title"),
            "The app memo calls itself:"
        );
        assert_eq!(label(&view, "profile:apps:app:memo:title:detail:0"), "メモ");

        let before = profile_of(
            vec![
                app("notes-sync", "Notes Sync", false, Default::default()),
                app(
                    "keeps-every-note-on-this-computer",
                    "Keeps every note on this computer",
                    false,
                    Default::default(),
                ),
                app("memo", "メモ", false, Default::default()),
            ],
            &[],
        );
        configuration::approve_commit_with_profile(
            &locations,
            &name,
            &first,
            &before,
            &Default::default(),
            1,
        )
        .unwrap();
        set_offered(&locations, &mut page, &first, &second, candidate);
        let view = page.view();
        assert_eq!(label(&view, "diff:apps:apps"), "New apps:");
        assert_eq!(label(&view, "diff:apps:apps:detail:0"), "sync");
        assert!(
            label(&view, "diff:apps:app:memo").starts_with("memo "),
            "{}",
            label(&view, "diff:apps:app:memo")
        );
        assert!(!label(&view, "diff:apps:app:memo").contains("メモ"));
        for row in &view.rows {
            if row.id.starts_with("diff:") {
                assert!(!row.label.contains("MARK"), "{}: {}", row.id, row.label);
            }
        }

        crate::service_locale::in_language(Language::German, || {
            let de = page.view();
            assert_eq!(
                label(&de, "profile:apps:app:notes-sync"),
                "notes-sync: kein Netzwerk."
            );
            assert_eq!(
                label(&de, "profile:apps:app:sync:title"),
                "Die App sync nennt sich:"
            );
            assert_eq!(
                label(&de, "profile:apps:app:sync:title:detail:0"),
                foreign_title
            );
            assert_eq!(
                label(&de, "profile:apps:app:memo:title"),
                "Die App memo nennt sich:"
            );
            assert_eq!(label(&de, "profile:apps:app:memo:title:detail:0"), "メモ");
            assert_eq!(label(&de, "diff:apps:apps:detail:0"), "sync");
            assert!(
                label(&de, "diff:apps:app:memo").starts_with("memo "),
                "{}",
                label(&de, "diff:apps:app:memo")
            );
        });
        draw(page);
    }

    /// No timer reads this page again, so everything another program changes
    /// about a listed repository has to be among the files it follows.
    #[test]
    fn the_page_follows_the_lists_and_the_record_of_every_repository_on_them() {
        let (_home, locations, mut page) = apps_repo();
        page.refresh();
        let name = RepositoryName::parse("apps").unwrap();
        let followed = page.followed();
        for file in [
            locations.configuration().to_owned(),
            locations.status_file(),
            locations.approvals(),
            installation::record_path(&locations, &name),
        ] {
            assert!(followed.contains(&file), "{}", file.display());
        }
        assert!(page_at(None).followed().is_empty());
    }
}
