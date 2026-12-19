use super::desktop_reader::DesktopReader;
use super::*;
use crate::lock_card::{self, Content, Document};
use seeddesk_ui::appearance::skin;

const MAX_PROVIDERS: usize = 8;
pub(super) const MAX_DIRECTORY_ENTRIES: usize = 128;
const POLL: Duration = Duration::from_secs(1);
pub(super) const LOCK_CARDS_DRAW: WidgetSite = widget_site!(Draw);

/// A capacity-one mailbox in each direction. Neither input, drawing, unlock,
/// nor destruction waits for I/O. A stuck filesystem can occupy one worker;
/// it cannot spawn replacement workers or accumulate pending requests.
pub(super) struct CardWorker<T> {
    reader: DesktopReader<(), T>,
    polled: Option<Instant>,
}

impl<T: Send + 'static> CardWorker<T> {
    pub(super) fn start(mut read: impl FnMut() -> T + Send + 'static) -> Option<Self> {
        let reader = DesktopReader::start("lock-card-reader", move |()| read())?;
        Some(Self {
            reader,
            polled: None,
        })
    }

    pub(super) fn refresh_next(&mut self) {
        self.polled = None;
    }

    pub(super) fn poll(&mut self, interval: Duration) -> Option<T> {
        let answer = self.reader.answer();
        let now = seeddesk_core::clock::behaviour();
        if self
            .polled
            .is_none_or(|last| now.saturating_duration_since(last) >= interval)
        {
            let _ = self.reader.request(());
            self.polled = Some(now);
        }
        answer
    }
}

/// Uses `O_NONBLOCK` to reject FIFOs without blocking and `O_NOFOLLOW` plus opened-fd metadata to
/// reject symlinks, non-regular files, and open-time replacements; runs off the desktop loop so
/// hung mounts cannot stall it.
pub(super) fn read_card_file(path: &Path, limit: u64) -> Option<(SystemTime, Vec<u8>)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    Some((metadata.modified().ok()?, bytes))
}

pub(super) fn read_card_document(path: &Path, id: &str) -> Option<(SystemTime, Document)> {
    let (written, bytes) = read_card_file(path, lock_card::MAX_BYTES)?;
    let document: Document = serde_json::from_slice(&bytes).ok()?;
    document.valid(id).then_some((written, document))
}

pub(super) fn lock_card_state_home(home: &Path) -> PathBuf {
    home.join(".local/state")
}

#[derive(Clone, Debug)]
pub(super) struct PublishedCard {
    pub(super) id: String,
    pub(super) document: Document,
}

pub(super) fn read_status_cards(
    state_home: &Path,
    repository_apps: &[(String, String)],
) -> Vec<PublishedCard> {
    let root = lock_card::directory(state_home);
    // Stopwatch is read independently of directory enumeration so a flood of
    // third-party files cannot evict this session's running clocks.
    let stopwatch = read_card_document(&root.join("stopwatch.json"), "stopwatch");
    let mut cards = BTreeMap::new();
    if let Some((_, document)) = stopwatch {
        cards.insert("stopwatch".to_owned(), document);
    }
    if fs::symlink_metadata(&root)
        .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
    {
        // Sandboxed repository apps are read solely from
        // `by-repository/<repository>/<id>/<id>.json` for their active catalog repository, never
        // from `by-app/` or a flat `<id>.json`.
        let repository_ids: BTreeSet<&str> =
            repository_apps.iter().map(|(id, _)| id.as_str()).collect();
        let by_repository = root.join("by-repository");
        if fs::symlink_metadata(&by_repository)
            .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
        {
            for (id, repository) in repository_apps {
                if cards.len() >= MAX_PROVIDERS {
                    break;
                }
                if id == "stopwatch" || !lock_card::valid_id(id) || !lock_card::valid_id(repository)
                {
                    continue;
                }
                let repo_dir = by_repository.join(repository);
                if !fs::symlink_metadata(&repo_dir)
                    .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
                {
                    continue;
                }
                let app_dir = repo_dir.join(id);
                if !fs::symlink_metadata(&app_dir)
                    .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
                {
                    continue;
                }
                if let Some((_, document)) =
                    read_card_document(&app_dir.join(format!("{id}.json")), id)
                {
                    if matches!(document.content, Content::Status { .. }) {
                        cards.insert(id.clone(), document);
                    }
                }
            }
        }
        if cards.len() < MAX_PROVIDERS {
            if let Ok(entries) = fs::read_dir(&root) {
                for entry in entries.take(MAX_DIRECTORY_ENTRIES).flatten() {
                    if cards.len() >= MAX_PROVIDERS {
                        break;
                    }
                    let name = entry.file_name();
                    let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".json")) else {
                        continue;
                    };
                    if id == "stopwatch"
                        || !lock_card::valid_id(id)
                        || repository_ids.contains(id)
                        || cards.contains_key(id)
                    {
                        continue;
                    }
                    if let Some((_, document)) = read_card_document(&entry.path(), id) {
                        if matches!(document.content, Content::Status { .. }) {
                            cards.insert(id.to_owned(), document);
                        }
                    }
                }
            }
        }
    }
    let mut cards: Vec<_> = cards
        .into_iter()
        .map(|(id, document)| PublishedCard { id, document })
        .collect();
    cards.sort_by_key(|card| (card.id != "stopwatch", card.id.clone()));
    cards
}

#[derive(Default)]
struct CardCache {
    worker: Option<CardWorker<Vec<PublishedCard>>>,
    started: bool,
    cards: Vec<PublishedCard>,
    first: usize,
    #[cfg(test)]
    held: bool,
}
thread_local! { static CARDS: RefCell<CardCache> = RefCell::new(CardCache::default()); }

pub(super) fn refresh_lock_cards() {
    CARDS.with(|cell| {
        let mut cache = cell.borrow_mut();
        #[cfg(test)]
        if cache.held {
            return;
        }
        if !cache.started {
            let Some(home) = session_home() else {
                return;
            };
            let state_home = lock_card_state_home(home);
            cache.started = true;
            cache.worker = CardWorker::start(move || {
                let repository_apps = warnings::published_repository_applications();
                read_status_cards(&state_home, &repository_apps)
            });
        }
        if let Some(cards) = cache.worker.as_mut().and_then(|worker| worker.poll(POLL)) {
            cache.cards = cards;
        }
    });
}

/// Clearing display state never joins a worker or spawns a new one. In
/// particular, repeated locking cannot multiply workers blocked in the kernel.
pub(super) fn forget_lock_cards() {
    CARDS.with(|cell| {
        let mut cache = cell.borrow_mut();
        #[cfg(test)]
        if cache.held {
            return;
        }
        cache.cards.clear();
        cache.first = 0;
        if let Some(worker) = &mut cache.worker {
            worker.refresh_next();
        }
    });
}

fn card_now_ms() -> u64 {
    seeddesk_core::clock::wall()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

pub(super) fn lock_card_rows() -> Vec<(String, String, String)> {
    let now = card_now_ms();
    CARDS.with(|cell| {
        cell.borrow()
            .cards
            .iter()
            .filter(|card| !card.document.expired(now))
            .flat_map(|card| match &card.document.content {
                Content::Status { rows } => rows
                    .iter()
                    .map(|row| {
                        (
                            card.id.clone(),
                            if card.document.title == row.label {
                                row.label.clone()
                            } else {
                                format!("{} · {}", card.document.title, row.label)
                            },
                            row.value.reading(now),
                        )
                    })
                    .collect::<Vec<_>>(),
                Content::Forecast(_) => Vec::new(),
            })
            .collect()
    })
}

/// This region is derived only from trusted shell dimensions. Cards never
/// move or reduce the prompt, PAM messages, or the forecast card's rectangle,
/// and stop above any privacy sign standing on the same screen.
pub(super) fn lock_cards_area(state: &DesktopState) -> Option<Rect> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    if !generation_state(state).locked() || lock_card_rows().is_empty() {
        return None;
    }
    let output_index = lock_text_output(state)?;
    let output = *state.outputs.get(output_index)?;
    let layout = lock_layout(output)?;
    let margin = lock_forecast_margin();
    let signs = camera_awareness_layout(state);
    let signs_top = signs
        .indicators
        .iter()
        .filter(|row| row.output == output_index)
        .map(|row| row.rectangle.y)
        .chain(
            signs
                .microphone
                .iter()
                .filter(|plate| plate.output == output_index)
                .map(|plate| plate.rectangle.y),
        )
        .min();
    let one_row_height = lock_card_row_height() + detail_font().line_height + 24;
    let center_width = layout.forecast.map_or(layout.field.width, |card| {
        card.width.max(layout.field.width)
    });
    let side_width = (output.width - center_width) / 2 - margin * 2;
    let minimum = shell_metric(|spacing| spacing.lock_card_min_width);
    let wanted_height = i32::try_from(lock_card_rows().len())
        .unwrap_or(0)
        .saturating_mul(lock_card_row_height())
        .saturating_add(detail_font().line_height + 24);
    if side_width >= minimum {
        let width = side_width.min(shell_metric(|spacing| spacing.lock_card_max_width));
        let top = layout.clock.max(output.y + margin);
        let available = match signs_top {
            Some(limit) => {
                let available = limit - margin - top;
                if available < one_row_height {
                    return None;
                }
                available
            }
            None => output.bottom() - margin - top,
        };
        return Some(Rect {
            x: output.right() - margin - width,
            y: top,
            width,
            height: wanted_height.min(available),
        });
    }
    let bottom = layout
        .forecast
        .map_or(layout.messages.bottom(), |card| card.bottom());
    let top = bottom + margin;
    let base_threshold = lock_card_row_height() + detail_font().line_height * 2;
    let (height, threshold) = match signs_top {
        Some(limit) => (limit - margin - top, base_threshold.max(one_row_height)),
        None => (output.bottom() - margin - top, base_threshold),
    };
    if height >= threshold {
        return Some(Rect {
            x: output.x + margin,
            y: top,
            width: output.width - margin * 2,
            height: height.min(wanted_height),
        });
    }
    None
}

fn lock_card_row_height() -> i32 {
    body_font().line_height + detail_font().line_height + 24
}
fn visible_rows(area: Rect) -> usize {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    usize::try_from((area.height - detail_font().line_height - 24) / lock_card_row_height())
        .unwrap_or(0)
        .max(1)
}

pub(super) fn scroll_lock_cards(state: &DesktopState, vertical: f64) -> bool {
    let Some(area) = lock_cards_area(state).filter(|area| area.contains(state.pointer)) else {
        return false;
    };
    let total = lock_card_rows().len();
    CARDS.with(|cell| {
        let mut cache = cell.borrow_mut();
        cache.first = if vertical.is_sign_negative() {
            cache.first.saturating_sub(1)
        } else {
            cache
                .first
                .saturating_add(1)
                .min(total.saturating_sub(visible_rows(area)))
        };
    });
    true
}

pub(super) fn lock_card_visible_rows(state: &DesktopState) -> Vec<(Rect, String, String)> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let Some(area) = lock_cards_area(state) else {
        return Vec::new();
    };
    let rows = lock_card_rows();
    let count = visible_rows(area);
    let first = CARDS.with(|cell| cell.borrow().first.min(rows.len().saturating_sub(count)));
    rows.into_iter()
        .skip(first)
        .take(count)
        .enumerate()
        .map(|(index, (_, label, value))| {
            (
                Rect {
                    x: area.x + 12,
                    y: area.y + 12 + i32::try_from(index).unwrap_or(0) * lock_card_row_height(),
                    width: area.width - 24,
                    height: lock_card_row_height(),
                },
                label,
                value,
            )
        })
        .collect()
}

pub(super) fn push_lock_cards(
    scene: &mut SceneLayers<'_>,
    grid: OutputGrid,
    state: &DesktopState,
    detail: SceneDetail,
) {
    // Discard optional cards before reducing the prompt's drawing detail.
    if detail != SceneDetail::IMAGES {
        return;
    }
    let Some(area) = lock_cards_area(state) else {
        return;
    };
    let rows = lock_card_rows();
    let count = visible_rows(area);
    let first = CARDS.with(|cell| cell.borrow().first.min(rows.len().saturating_sub(count)));
    let padding = 12;
    skin::card(
        &mut ScenePainter::layers(scene, grid)
            .claiming(Claim::Ground)
            .edge_under_face(),
        &shell_theme(),
        self::area(area),
        &lock_card_look(),
        skin::State::REST,
    );
    for (rectangle, label, value) in lock_card_visible_rows(state) {
        push_label(
            scene,
            grid,
            detail_font(),
            &fitted_text(detail_font(), &label, rectangle.width),
            rectangle.x,
            rectangle.y,
            lock_dim_text_rgba(),
        );
        push_label(
            scene,
            grid,
            body_font(),
            &fitted_text(body_font(), &value, rectangle.width),
            rectangle.x,
            rectangle.y + detail_font().line_height + 6,
            text_rgba(),
        );
    }
    if rows.len() > count {
        let page = format!(
            "{}–{} / {}",
            first + 1,
            (first + count).min(rows.len()),
            rows.len()
        );
        push_label(
            scene,
            grid,
            detail_font(),
            &page,
            area.x + padding,
            area.bottom() - detail_font().line_height - padding,
            lock_dim_text_rgba(),
        );
    }
}

#[cfg(test)]
pub(super) fn hold_lock_cards(cards: Vec<PublishedCard>) {
    CARDS.with(|cell| {
        *cell.borrow_mut() = CardCache {
            held: true,
            cards,
            ..CardCache::default()
        }
    });
}
#[cfg(test)]
pub(super) fn release_lock_cards() {
    CARDS.with(|cell| *cell.borrow_mut() = CardCache::default());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock_card::{Row, Value};
    use std::os::unix::fs::symlink;

    fn status_card(title: &str) -> Document {
        Document {
            schema: lock_card::SCHEMA,
            title: title.into(),
            expires_at_ms: None,
            content: Content::Status {
                rows: vec![Row {
                    label: "State".into(),
                    value: Value::Text { text: "OK".into() },
                }],
            },
        }
    }

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(id, repository)| ((*id).to_owned(), (*repository).to_owned()))
            .collect()
    }

    #[test]
    fn by_repository_lock_cards_load_only_listed_repository_and_skip_flat_for_listed_ids() {
        let state_home = tempfile::tempdir().unwrap();
        let root = lock_card::directory(state_home.path());
        lock_card::publish(state_home.path(), "alpha", &status_card("Flat Alpha")).unwrap();
        lock_card::publish(state_home.path(), "beta", &status_card("Flat Beta")).unwrap();
        lock_card::publish(
            state_home.path(),
            "legacy-only",
            &status_card("Legacy Only"),
        )
        .unwrap();

        // Old `by-app/alpha/alpha.json` is never read.
        let old_dir = root.join("by-app/alpha");
        fs::create_dir_all(&old_dir).unwrap();
        seeddesk_atomic_file::write(
            old_dir.join("alpha.json"),
            serde_json::to_vec(&status_card("Old By-App Alpha")).unwrap(),
        )
        .unwrap();

        let repo_a_alpha = root.join("by-repository/repo-a/alpha");
        let repo_b_alpha = root.join("by-repository/repo-b/alpha");
        fs::create_dir_all(&repo_a_alpha).unwrap();
        fs::create_dir_all(&repo_b_alpha).unwrap();
        seeddesk_atomic_file::write(
            repo_a_alpha.join("alpha.json"),
            serde_json::to_vec(&status_card("Repo A Alpha")).unwrap(),
        )
        .unwrap();
        seeddesk_atomic_file::write(
            repo_b_alpha.join("alpha.json"),
            serde_json::to_vec(&status_card("Repo B Alpha")).unwrap(),
        )
        .unwrap();

        // Listed `alpha` from repo-b reads only repo-b; listed `beta` whose
        // folder has no card does not fall back to flat `beta.json`; unlisted
        // `legacy-only` still reads its flat file.
        let cards = read_status_cards(
            state_home.path(),
            &pairs(&[("alpha", "repo-b"), ("beta", "repo-a")]),
        );
        let summary: Vec<(&str, &str)> = cards
            .iter()
            .map(|card| (card.id.as_str(), card.document.title.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![("alpha", "Repo B Alpha"), ("legacy-only", "Legacy Only")]
        );

        // When `beta` is no longer listed as sandboxed, its flat file is read
        // again, and switching `alpha` to repo-a reads only repo-a.
        let cards = read_status_cards(state_home.path(), &pairs(&[("alpha", "repo-a")]));
        let summary: Vec<(&str, &str)> = cards
            .iter()
            .map(|card| (card.id.as_str(), card.document.title.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("alpha", "Repo A Alpha"),
                ("beta", "Flat Beta"),
                ("legacy-only", "Legacy Only"),
            ]
        );
    }

    #[test]
    fn by_repository_lock_cards_ignore_impersonated_filenames_and_stopwatch() {
        let state_home = tempfile::tempdir().unwrap();
        let root = lock_card::directory(state_home.path());

        // A sandboxed app under `by-repository/repo-a/alpha` writing
        // `stopwatch.json` or `other.json` must never impersonate `stopwatch`
        // or another publisher.
        let alpha_dir = root.join("by-repository/repo-a/alpha");
        fs::create_dir_all(&alpha_dir).unwrap();
        seeddesk_atomic_file::write(
            alpha_dir.join("stopwatch.json"),
            serde_json::to_vec(&status_card("Spoofed Stopwatch")).unwrap(),
        )
        .unwrap();
        seeddesk_atomic_file::write(
            alpha_dir.join("other.json"),
            serde_json::to_vec(&status_card("Spoofed Other")).unwrap(),
        )
        .unwrap();
        seeddesk_atomic_file::write(
            alpha_dir.join("alpha.json"),
            serde_json::to_vec(&status_card("Real Alpha")).unwrap(),
        )
        .unwrap();

        // A `by-repository/repo-a/stopwatch/stopwatch.json` entry is refused so
        // built-in stopwatch cards cannot be shadowed via `by-repository`.
        let fake_stopwatch_dir = root.join("by-repository/repo-a/stopwatch");
        fs::create_dir_all(&fake_stopwatch_dir).unwrap();
        seeddesk_atomic_file::write(
            fake_stopwatch_dir.join("stopwatch.json"),
            serde_json::to_vec(&status_card("Shadow Stopwatch")).unwrap(),
        )
        .unwrap();

        let cards = read_status_cards(
            state_home.path(),
            &pairs(&[("alpha", "repo-a"), ("stopwatch", "repo-a")]),
        );
        let summary: Vec<(&str, &str)> = cards
            .iter()
            .map(|card| (card.id.as_str(), card.document.title.as_str()))
            .collect();
        assert_eq!(summary, vec![("alpha", "Real Alpha")]);
    }

    #[test]
    fn by_repository_lock_cards_reject_symlinks() {
        let state_home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = lock_card::directory(state_home.path());
        let by_repo = root.join("by-repository");
        let repo_a = by_repo.join("repo-a");
        fs::create_dir_all(&repo_a).unwrap();

        // 1. Symlinked `by-repository/<repo>` directory is rejected.
        let outside_repo = outside.path().join("linked-repo");
        fs::create_dir_all(outside_repo.join("repo-escape")).unwrap();
        seeddesk_atomic_file::write(
            outside_repo.join("repo-escape/repo-escape.json"),
            serde_json::to_vec(&status_card("Escaped Repo")).unwrap(),
        )
        .unwrap();
        symlink(&outside_repo, by_repo.join("linked-repo")).unwrap();

        // 2. Symlinked `by-repository/<repo>/<id>` directory is rejected.
        let outside_dir = outside.path().join("linked-app");
        fs::create_dir_all(&outside_dir).unwrap();
        seeddesk_atomic_file::write(
            outside_dir.join("linked-app.json"),
            serde_json::to_vec(&status_card("Escaped Dir")).unwrap(),
        )
        .unwrap();
        symlink(&outside_dir, repo_a.join("linked-app")).unwrap();

        // 3. Real `by-repository/<repo>/<id>` with symlinked `<id>.json` is rejected.
        let file_link_dir = repo_a.join("file-link");
        fs::create_dir_all(&file_link_dir).unwrap();
        let outside_file = outside.path().join("file-link.json");
        seeddesk_atomic_file::write(
            &outside_file,
            serde_json::to_vec(&status_card("Escaped File")).unwrap(),
        )
        .unwrap();
        symlink(&outside_file, file_link_dir.join("file-link.json")).unwrap();

        // 4. Real sibling card still loads cleanly.
        let real_dir = repo_a.join("good-app");
        fs::create_dir_all(&real_dir).unwrap();
        seeddesk_atomic_file::write(
            real_dir.join("good-app.json"),
            serde_json::to_vec(&status_card("Good App")).unwrap(),
        )
        .unwrap();

        let listed = pairs(&[
            ("repo-escape", "linked-repo"),
            ("linked-app", "repo-a"),
            ("file-link", "repo-a"),
            ("good-app", "repo-a"),
        ]);
        let cards = read_status_cards(state_home.path(), &listed);
        assert_eq!(
            cards
                .iter()
                .map(|card| card.id.as_str())
                .collect::<Vec<_>>(),
            vec!["good-app"]
        );

        // 5. Symlinked `by-repository` root itself is rejected.
        let state_home_2 = tempfile::tempdir().unwrap();
        let root_2 = lock_card::directory(state_home_2.path());
        fs::create_dir_all(&root_2).unwrap();
        symlink(&by_repo, root_2.join("by-repository")).unwrap();
        assert!(read_status_cards(state_home_2.path(), &listed).is_empty());
    }
}
