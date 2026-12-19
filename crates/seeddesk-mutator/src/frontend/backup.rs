//! Both the Save as prompt and disk backup wait on external/disk I/O, so they run on a worker
//! thread reporting over a channel; the window never blocks on either.
use super::*;
use crate::store_backup::{self, Backup, BackupProgress, BackupRequest, BackupStep};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum BackupStatus {
    #[default]
    Idle,
    Choosing,
    Running(BackupProgress),
    Saved {
        path: PathBuf,
        bytes: u64,
        files: usize,
        opening: bool,
        opening_error: Option<String>,
    },
    Failed(String),
}

impl BackupStatus {
    pub(crate) fn opening_error(&self) -> Option<&str> {
        match self {
            Self::Saved { opening_error, .. } => opening_error.as_deref(),
            _ => None,
        }
    }
    pub(crate) fn busy(&self) -> bool {
        matches!(self, Self::Choosing | Self::Running(_))
    }

    /// The line under the page's buttons, and whether it reports a failure.
    pub(crate) fn line(&self) -> Option<(String, bool)> {
        match self {
            Self::Idle => None,
            Self::Choosing => Some((
                "Choose a folder and a name in File Explorer, then press Save.".to_owned(),
                false,
            )),
            Self::Running(BackupProgress {
                step: BackupStep::Copying,
                percent,
            }) => Some((format!("Copying the conversations… {percent}%"), false)),
            Self::Running(BackupProgress {
                step: BackupStep::Compressing,
                percent,
            }) => Some((format!("Compressing… {percent}%"), false)),
            Self::Saved {
                path, bytes, files, ..
            } => Some((
                format!(
                    "Saved {files} files as {} ({}) in {}.",
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    crate::storage::storage_bytes_label(*bytes),
                    path.parent()
                        .map(|folder| folder.display().to_string())
                        .unwrap_or_default()
                ),
                false,
            )),
            Self::Failed(reason) => Some((reason.clone(), true)),
        }
    }
}

/// Every question a test answered, as the folder it opened in and the name it
/// suggested.
#[cfg(test)]
pub(crate) type AskedQuestions = Arc<std::sync::Mutex<Vec<(Option<PathBuf>, String)>>>;

#[derive(Clone, Debug)]
pub(crate) enum SaveFileQuestion {
    Desktop,
    /// A test answers it: a file, or the window closed without one. Each
    /// question is kept in `asked`.
    #[cfg(test)]
    Answered {
        answer: Option<SaveDestination>,
        asked: AskedQuestions,
    },
}

enum BackupUpdate {
    Chosen(PathBuf),
    Unchosen,
    Progress(BackupProgress),
    Finished(Result<Backup, String>),
}

pub(crate) struct BackupWork {
    pub(crate) question: SaveFileQuestion,
    pub(crate) seven_zip: PathBuf,
    pub(super) sequence: u64,
    /// The folder the last backup went into, which the next question opens
    /// in.
    last_folder: Option<PathBuf>,
    updates: Option<Receiver<BackupUpdate>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Default for BackupWork {
    fn default() -> Self {
        Self {
            question: SaveFileQuestion::Desktop,
            seven_zip: PathBuf::from(store_backup::SEVEN_ZIP_PATH),
            sequence: 0,
            last_folder: None,
            updates: None,
            thread: None,
        }
    }
}

fn ask_where_to_save(
    question: &SaveFileQuestion,
    folder: Option<&Path>,
    name: &str,
) -> Result<Option<SaveDestination>> {
    match question {
        SaveFileQuestion::Desktop => choose_where_to_save_in_file_explorer(&SaveQuestion {
            title: "Save the Mutator backup",
            accept: "Save",
            folder,
            name,
            kind: ("Zip archives", &["*.zip"]),
        }),
        #[cfg(test)]
        SaveFileQuestion::Answered { answer, asked } => {
            asked
                .lock()
                .unwrap()
                .push((folder.map(Path::to_owned), name.to_owned()));
            Ok(answer.clone())
        }
    }
}

impl Mutator {
    pub(super) fn start_backup(&mut self) {
        if self.settings.backup.busy() {
            return;
        }
        let shared_state = self.chat_store.shared_state_directory.clone();
        let question = self.backup.question.clone();
        let seven_zip = self.backup.seven_zip.clone();
        let start = self.backup.last_folder.clone();
        let (sender, updates) = mpsc::channel();
        let spawned = thread::Builder::new()
            .name("mutator-backup".to_owned())
            .spawn(move || {
                let now =
                    libc::time_t::try_from(seeddesk_core::clock::wall_since_epoch().as_secs())
                        .unwrap_or(libc::time_t::MAX);
                let name = store_backup::suggested_backup_name(now)
                    .unwrap_or_else(|_| "seeddesk-mutator-backup.zip".to_owned());
                let destination = match ask_where_to_save(&question, start.as_deref(), &name) {
                    Ok(Some(destination)) => destination,
                    Ok(None) => {
                        let _ = sender.send(BackupUpdate::Unchosen);
                        return;
                    }
                    Err(error) => {
                        let _ = sender.send(BackupUpdate::Finished(Err(format!(
                            "Could not choose where to save the backup: {error:#}"
                        ))));
                        return;
                    }
                };
                let _ = sender.send(BackupUpdate::Chosen(destination.file.clone()));
                let made = store_backup::back_up(
                    &BackupRequest {
                        shared_state: &shared_state,
                        destination: &destination.file,
                        replace: destination.replace,
                        seven_zip: &seven_zip,
                    },
                    &mut |progress| {
                        let _ = sender.send(BackupUpdate::Progress(progress));
                    },
                )
                .map_err(|error| format!("The backup was not saved: {error:#}"));
                let _ = sender.send(BackupUpdate::Finished(made));
            });
        match spawned {
            Ok(thread) => {
                self.backup.sequence = self
                    .backup
                    .sequence
                    .checked_add(1)
                    .expect("backup sequence exhausted");
                self.backup.updates = Some(updates);
                self.backup.thread = Some(thread);
                self.settings.backup = BackupStatus::Choosing;
                let _ = diagnostic_line("mutator_backup_started\n".to_owned());
            }
            Err(error) => {
                self.settings.backup =
                    BackupStatus::Failed(format!("Could not start the backup: {error}"));
            }
        }
        self.frames.invalidate();
    }

    pub(super) fn poll_backup(&mut self) {
        let Some(updates) = self.backup.updates.as_ref() else {
            return;
        };
        let mut changed = false;
        let mut ended = false;
        loop {
            match updates.try_recv() {
                Ok(BackupUpdate::Chosen(file)) => {
                    self.backup.last_folder = file.parent().map(Path::to_owned);
                    self.settings.backup = BackupStatus::Running(BackupProgress {
                        step: BackupStep::Copying,
                        percent: 0,
                    });
                }
                Ok(BackupUpdate::Unchosen) => {
                    self.settings.backup = BackupStatus::Idle;
                    ended = true;
                }
                Ok(BackupUpdate::Progress(progress)) => {
                    self.settings.backup = BackupStatus::Running(progress);
                }
                Ok(BackupUpdate::Finished(Ok(backup))) => {
                    let _ = diagnostic_line(format!(
                        "mutator_backup_finished saved=true files={} bytes={}\n",
                        backup.files, backup.bytes
                    ));
                    self.settings.backup = BackupStatus::Saved {
                        path: backup.path,
                        bytes: backup.bytes,
                        files: backup.files,
                        opening: false,
                        opening_error: None,
                    };
                    ended = true;
                }
                Ok(BackupUpdate::Finished(Err(reason))) => {
                    let _ = diagnostic_line("mutator_backup_finished saved=false\n".to_owned());
                    self.settings.backup = BackupStatus::Failed(reason);
                    ended = true;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if self.settings.backup.busy() {
                        self.settings.backup = BackupStatus::Failed(
                            "The backup stopped unexpectedly. Nothing was saved; try again."
                                .to_owned(),
                        );
                    }
                    ended = true;
                }
            }
            changed = true;
            if ended {
                break;
            }
        }
        if ended {
            self.backup.updates = None;
            // The thread said its last word, so this only waits for it to
            // return.
            if let Some(thread) = self.backup.thread.take() {
                let _ = thread.join();
            }
        }
        if changed {
            self.frames.invalidate();
        }
    }

    pub(super) fn show_backup_in_file_explorer(&mut self) {
        let BackupStatus::Saved { path, .. } = &self.settings.backup else {
            return;
        };
        let Some(folder) = path.parent().map(Path::to_owned) else {
            return;
        };
        let saved = path.clone();
        if let BackupStatus::Saved {
            opening,
            opening_error,
            ..
        } = &mut self.settings.backup
        {
            *opening = true;
            *opening_error = None;
        }
        self.enqueue_directory_open(directory_open::DirectoryOrigin::Backup {
            sequence: self.backup.sequence,
            saved,
            path: folder,
        });
    }

    /// Wait for the backup thread to end and take in what it said, so a test
    /// reads its outcome without racing it.
    #[cfg(test)]
    pub(crate) fn finish_backup(&mut self) {
        if let Some(thread) = self.backup.thread.take() {
            thread.join().expect("the backup thread ends");
        }
        self.poll_backup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::headless::HeadlessMutator;

    fn middle(area: Area) -> (f64, f64) {
        (
            f64::from(area.x + area.width / 2),
            f64::from(area.y + area.height / 2),
        )
    }

    #[test]
    fn the_backup_page_saves_every_conversation_as_the_file_the_person_named() {
        seeddesk_test_seal::seal_test!();
        let mut headless = HeadlessMutator::open();
        let chat = "0123456789abcdef0123456789abcdef";
        headless.store_chat(chat);
        let folder = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let seven_zip = tools.path().join("7z");
        seeddesk_test_seal::descriptors::write_executable(
            &seven_zip,
            b"#!/bin/sh\nfor a; do case \"$a\" in --) break ;; -*) ;; *) out=\"$a\" ;; esac; done\nprintf ' 50%%\\r100%%\\n'\nfind . -type f | LC_ALL=C sort > \"$out.new\" && mv -- \"$out.new\" \"$out\"\n",
        )
        .unwrap();
        headless.mutator.backup.seven_zip = seven_zip;
        let named = folder.path().join("before the move.zip");
        let asked = AskedQuestions::default();
        headless.mutator.backup.question = SaveFileQuestion::Answered {
            answer: Some(SaveDestination {
                file: named.clone(),
                replace: false,
            }),
            asked: Arc::clone(&asked),
        };

        headless.focus();
        headless.pick_window_menu(WindowMenuEntry::Settings);
        headless.settle_filesystem();
        let sidebar = headless.mutator.sidebar_width;
        let width = i32::try_from(headless.mutator.width).unwrap();
        let content_top = headless.mutator.content_top();
        let tabs = settings_tabs_layout(sidebar, width, content_top);
        assert_eq!(
            headless.mutator.click_target(middle(tabs.backup)),
            Some(ClickTarget::SettingsBackupPage)
        );
        headless.click_area(tabs.backup);
        assert_eq!(headless.mutator.settings.page, SettingsPage::Backup);
        let layout = backup_layout(
            sidebar,
            width,
            settings_page_content_top(sidebar, width, content_top),
        );
        assert_eq!(
            headless.mutator.click_target(middle(layout.export)),
            Some(ClickTarget::SettingsStartBackup)
        );
        assert_ne!(
            headless.mutator.click_target(middle(layout.show)),
            Some(ClickTarget::SettingsShowBackup),
            "there is no backup to show yet"
        );

        headless.click_area(layout.export);
        assert_eq!(headless.mutator.settings.backup, BackupStatus::Choosing);
        // A second press while the first backup runs starts no other.
        headless.click_area(layout.export);
        headless.mutator.finish_backup();
        let BackupStatus::Saved { path, files, .. } = headless.mutator.settings.backup.clone()
        else {
            panic!(
                "the backup was saved: {:?}",
                headless.mutator.settings.backup
            );
        };
        assert_eq!(path, named, "the backup has the name the person gave it");
        {
            let asked = asked.lock().unwrap();
            let [(start, suggested)] = asked.as_slice() else {
                panic!("one press asked once: {asked:?}");
            };
            assert_eq!(*start, None, "the first question opens in the home folder");
            assert!(
                suggested.starts_with("seeddesk-mutator-backup-") && suggested.ends_with(".zip"),
                "the person starts from a dated name: {suggested}"
            );
        }
        let listing = fs::read_to_string(&path).unwrap();
        assert!(
            listing.contains(&format!(
                "./{}/{chat}.jsonl",
                crate::store::CHAT_STORE_DIRECTORY_NAME
            )),
            "the chat's conversation is in the backup: {listing}"
        );
        assert_eq!(files, listing.lines().count());
        assert_eq!(
            fs::read_dir(folder.path()).unwrap().count(),
            1,
            "one press made one backup"
        );
        assert_eq!(
            headless.mutator.click_target(middle(layout.show)),
            Some(ClickTarget::SettingsShowBackup)
        );
        headless.draw();

        // Closing the question without choosing makes nothing, and the
        // question opened where the last backup went.
        headless.mutator.backup.question = SaveFileQuestion::Answered {
            answer: None,
            asked: Arc::clone(&asked),
        };
        headless.press_key(Keysym::Return, None);
        headless.mutator.finish_backup();
        assert_eq!(headless.mutator.settings.backup, BackupStatus::Idle);
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
        assert_eq!(
            asked.lock().unwrap().last().map(|(start, _)| start.clone()),
            Some(Some(folder.path().to_owned()))
        );

        // A name already there is replaced only when the person agreed to.
        headless.mutator.backup.question = SaveFileQuestion::Answered {
            answer: Some(SaveDestination {
                file: named.clone(),
                replace: false,
            }),
            asked: Arc::clone(&asked),
        };
        headless.press_key(Keysym::Return, None);
        headless.mutator.finish_backup();
        let BackupStatus::Failed(reason) = headless.mutator.settings.backup.clone() else {
            panic!(
                "an unagreed replacement fails: {:?}",
                headless.mutator.settings.backup
            );
        };
        assert!(
            reason.contains("already exists, and nothing was replaced"),
            "{reason}"
        );
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
    }
}
