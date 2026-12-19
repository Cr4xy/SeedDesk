use super::*;
use std::sync::mpsc;

/// Captured filesystem facts only. The worker never reads shell thread locals.
#[derive(Clone)]
pub(super) enum DesktopMutation {
    Create {
        directory: PathBuf,
        kind: NewEntry,
    },
    Trash {
        path: PathBuf,
        files: PathBuf,
        notes: PathBuf,
        name: Vec<u8>,
        went: WallClockTime,
    },
    Rename {
        directory: PathBuf,
        name: Vec<u8>,
        wanted: String,
        directory_kind: bool,
    },
}

impl DesktopMutation {
    fn directory(&self) -> &Path {
        match self {
            Self::Create { directory, .. } | Self::Rename { directory, .. } => directory,
            Self::Trash { path, .. } => path.parent().expect("desktop item has a parent"),
        }
    }
    fn paths(&self) -> Vec<PathBuf> {
        match self {
            Self::Create { .. } => Vec::new(),
            Self::Trash { path, .. } => vec![path.clone()],
            Self::Rename {
                directory,
                name,
                wanted,
                ..
            } => vec![
                directory.join(OsStr::from_bytes(name)),
                directory.join(wanted),
            ],
        }
    }
    fn conflicts(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Create {
                    directory: a,
                    kind: x,
                },
                Self::Create {
                    directory: b,
                    kind: y,
                },
            ) => a == b && x == y,
            (Self::Create { .. }, _) | (_, Self::Create { .. }) => false,
            _ => self.paths().iter().any(|path| other.paths().contains(path)),
        }
    }
    fn run(&self) -> io::Result<Option<DesktopEntry>> {
        self.run_with(rename_without_replacing)
    }
    fn run_with(
        &self,
        mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<Option<DesktopEntry>> {
        match self {
            Self::Create { directory, kind } => {
                let mut attempt = 0_u64;
                loop {
                    let name = numbered_name(kind.name().as_bytes(), attempt);
                    let path = directory.join(OsStr::from_bytes(&name));
                    let made = match kind {
                        NewEntry::Folder => fs::create_dir(&path),
                        NewEntry::File => fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&path)
                            .map(drop),
                    };
                    match made {
                        Ok(()) => {
                            return Ok(Some(DesktopEntry {
                                name: name.clone(),
                                label: String::from_utf8_lossy(&name).into_owned(),
                                directory: *kind == NewEntry::Folder,
                            }))
                        }
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                            attempt = attempt.checked_add(1).ok_or_else(|| {
                                io::Error::other("The name counter is exhausted.")
                            })?;
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            Self::Trash {
                path,
                files,
                notes,
                name,
                went,
            } => {
                for directory in [files, notes] {
                    fs::create_dir_all(directory)?;
                }
                let mut attempt = 0_u64;
                loop {
                    let taken = numbered_name(name, attempt);
                    let mut note_name = taken.clone();
                    note_name.extend_from_slice(TRASH_INFO_SUFFIX.as_bytes());
                    let note = notes.join(OsStr::from_bytes(&note_name));
                    match fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&note)
                    {
                        Ok(mut file) => {
                            let moved = file
                                .write_all(trash_note(path, *went).as_bytes())
                                .and_then(|()| {
                                    rename(path, &files.join(OsStr::from_bytes(&taken)))
                                });
                            if let Err(error) = moved {
                                fs::remove_file(&note)?;
                                if error.kind() == io::ErrorKind::AlreadyExists {
                                    attempt = attempt.checked_add(1).ok_or_else(|| {
                                        io::Error::other("The name counter is exhausted.")
                                    })?;
                                    continue;
                                }
                                return Err(error);
                            }
                            return Ok(None);
                        }
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                            attempt = attempt.checked_add(1).ok_or_else(|| {
                                io::Error::other("The name counter is exhausted.")
                            })?;
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            Self::Rename {
                directory,
                name,
                wanted,
                directory_kind,
            } => {
                rename(
                    &directory.join(OsStr::from_bytes(name)),
                    &directory.join(wanted),
                )?;
                Ok(Some(DesktopEntry {
                    name: wanted.as_bytes().to_vec(),
                    label: wanted.clone(),
                    directory: *directory_kind,
                }))
            }
        }
    }
}

struct MutationTicket {
    operation: DesktopMutation,
    editor: Option<u64>,
    rename_epoch: u64,
    keyboard_epoch: u64,
    keyboard_owner: Option<CreationKeyboardOwner>,
}
type Outcome = (u64, io::Result<Option<DesktopEntry>>, bool);

#[derive(PartialEq, Eq)]
struct CreationKeyboardOwner {
    route: InteractionOwner,
    window: Option<u64>,
    surface: Option<WidgetSite>,
}

impl CreationKeyboardOwner {
    fn of(state: &DesktopState) -> Self {
        Self {
            route: InteractionRoute::of(state).keyboard(),
            window: state.focused_window,
            // The context menu issuing Create dismisses itself in this action.
            surface: front(state)
                .map(|(site, _)| site)
                .filter(|site| *site != MENU_PANEL_DRAW),
        }
    }
}

thread_local! { static DESKTOP_KEYBOARD_EPOCH: Cell<u64> = const { Cell::new(0) }; }
pub(super) fn note_desktop_keyboard_action() {
    DESKTOP_KEYBOARD_EPOCH.with(|epoch| epoch.set(epoch.get().wrapping_add(1)));
}

pub(super) fn bind_desktop_creation_keyboard(id: u64, state: &DesktopState) {
    DESKTOP_MUTATIONS.with(|held| {
        if let Some(ticket) = held.borrow_mut().pending.get_mut(&id) {
            ticket.keyboard_owner = Some(CreationKeyboardOwner::of(state));
        }
    });
}

#[derive(Default)]
struct MutationLane {
    next: u64,
    pending: BTreeMap<u64, MutationTicket>,
    #[cfg(not(test))]
    sender: Option<mpsc::Sender<(u64, DesktopMutation)>>,
    receiver: Option<mpsc::Receiver<Outcome>>,
    #[cfg(test)]
    requests: VecDeque<(u64, DesktopMutation)>,
}

thread_local! { static DESKTOP_MUTATIONS: RefCell<MutationLane> = RefCell::new(MutationLane::default()); }

pub(super) fn submit_desktop_mutation(
    operation: DesktopMutation,
    editor: Option<u64>,
) -> io::Result<u64> {
    DESKTOP_MUTATIONS.with(|held| {
        let lane = &mut *held.borrow_mut();
        if lane
            .pending
            .values()
            .any(|ticket| ticket.operation.conflicts(&operation))
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Wait for the current change to finish, then try again.",
            ));
        }
        let id = lane
            .next
            .checked_add(1)
            .ok_or_else(|| io::Error::other("SeedDesk could not start another file change. Try again after restarting SeedDesk."))?;
        #[cfg(not(test))]
        {
            if lane.sender.is_none() {
                let (sender, requests) = mpsc::channel::<(u64, DesktopMutation)>();
                let (answers, receiver) = mpsc::sync_channel(1);
                std::thread::Builder::new()
                    .name("desktop-files".into())
                    .spawn(move || {
                        while let Ok((id, operation)) = requests.recv() {
                            let outcome = operation.run();
                            if answers.send((id, outcome, false)).is_err() {
                                break;
                            }
                        }
                    })?;
                lane.sender = Some(sender);
                lane.receiver = Some(receiver);
            }
            lane.sender
                .as_ref()
                .unwrap()
                .send((id, operation.clone()))
                .map_err(|_| io::Error::other("The file change could not start. Try again."))?;
        }
        #[cfg(test)]
        lane.requests.push_back((id, operation.clone()));
        lane.next = id;
        lane.pending.insert(
            id,
            MutationTicket {
                operation,
                editor,
                rename_epoch: desktop_rename_epoch(),
                keyboard_epoch: DESKTOP_KEYBOARD_EPOCH.with(Cell::get),
                keyboard_owner: None,
            },
        );
        Ok(id)
    })
}

fn complete_desktop_mutation(
    state: &mut DesktopState,
    id: u64,
    outcome: io::Result<Option<DesktopEntry>>,
    uncertain: bool,
) {
    let ticket = DESKTOP_MUTATIONS.with(|held| held.borrow_mut().pending.remove(&id));
    let Some(ticket) = ticket else { return };
    if desktop_path(None).as_deref() != Some(ticket.operation.directory()) {
        return;
    }
    match outcome {
        Ok(entry) => {
            let previous = match &ticket.operation {
                DesktopMutation::Rename { name, .. } | DesktopMutation::Trash { name, .. } => {
                    Some(name.as_slice())
                }
                _ => None,
            };
            desktop_entry_changed(previous, entry.clone());
            if previous
                .is_some_and(|name| desktop_rename().is_some_and(|rename| rename.name == name))
            {
                set_desktop_rename(None);
            }
            if let Some(editor) = ticket.editor {
                if desktop_rename()
                    .is_some_and(|rename| rename.identity == editor && rename.pending == Some(id))
                {
                    set_desktop_rename(None);
                }
            } else if matches!(ticket.operation, DesktopMutation::Create { .. })
                && desktop_rename().is_none()
                && ticket.rename_epoch == desktop_rename_epoch()
                && ticket.keyboard_epoch == DESKTOP_KEYBOARD_EPOCH.with(Cell::get)
                && ticket
                    .keyboard_owner
                    .as_ref()
                    .is_some_and(|owner| *owner == CreationKeyboardOwner::of(state))
                && generation_state(state).desktop_menu.is_none()
                && !generation_state(state).locked()
                && generation_state(state).authentication.is_none()
                && generation_state(state).snip.is_none()
            {
                if let Some(entry) = entry {
                    begin_desktop_rename(state, Some(&entry.name));
                }
            }
        }
        Err(error) => {
            if let Some(editor) = ticket.editor {
                DESKTOP_RENAME.with(|held| {
                    if let Some(rename) = held
                        .borrow_mut()
                        .as_mut()
                        .filter(|rename| rename.identity == editor && rename.pending == Some(id))
                    {
                        rename.pending = None;
                        rename.error = Some(if uncertain {
                            eprintln!("desktop_rename_result_unconfirmed error={error}");
                            RenameRefusal::WorkerStopped
                        } else {
                            RenameRefusal::from_io(error)
                        });
                    }
                });
            } else if matches!(ticket.operation, DesktopMutation::Trash { .. }) {
                eprintln!("desktop_trash_failed uncertain={uncertain} error={error}");
                report_desktop_trash_failure(state, uncertain);
            } else {
                eprintln!("desktop_entry_not_created error={error}");
            }
        }
    }
}

pub(super) fn poll_desktop_mutations(state: &mut DesktopState) {
    let results = DESKTOP_MUTATIONS.with(|held| {
        let lane = &mut *held.borrow_mut();
        let mut results = Vec::new();
        if let Some(receiver) = lane.receiver.as_ref() {
            loop {
                match receiver.try_recv() {
                    Ok(result) => results.push(result),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        eprintln!("desktop_file_worker_disconnected pending={}", lane.pending.len());
                        results.extend(lane.pending.keys().filter(|id| !results.iter().any(|(finished, _, _)| finished == *id)).map(|id| (*id, Err(io::Error::other("SeedDesk could not confirm whether the file changed. Check it in File Explorer before trying again.")), true)).collect::<Vec<_>>());
                        lane.receiver = None;
                        #[cfg(not(test))] { lane.sender = None; }
                        break;
                    }
                }
            }
        }
        results
    });
    for (id, result, uncertain) in results {
        complete_desktop_mutation(state, id, result, uncertain);
    }
}

pub(super) fn desktop_mutation_wake(state: &mut DesktopState) {
    if DESKTOP_MUTATIONS.with(|held| !held.borrow().pending.is_empty()) {
        request_wake(state, 200_000);
    }
}

#[cfg(test)]
pub(super) fn complete_desktop_mutations(state: &mut DesktopState) {
    loop {
        let request = DESKTOP_MUTATIONS.with(|held| held.borrow_mut().requests.pop_front());
        let Some((id, operation)) = request else {
            break;
        };
        complete_desktop_mutation(state, id, operation.run(), false);
    }
}

#[cfg(test)]
pub(super) fn disconnect_desktop_mutations() {
    let (sender, receiver) = mpsc::channel();
    drop(sender);
    DESKTOP_MUTATIONS.with(|held| {
        let mut lane = held.borrow_mut();
        lane.requests.clear();
        lane.receiver = Some(receiver);
    });
}

pub(super) fn desktop_menu_action_busy(state: &DesktopState, action: DesktopMenuAction) -> bool {
    let menu = desktop_menu_state(state);
    let target = menu
        .as_ref()
        .and_then(|menu| menu.entry.as_deref())
        .and_then(|name| desktop_path(Some(name)));
    let directory = desktop_path(None);
    DESKTOP_MUTATIONS.with(|held| held.borrow().pending.values().any(|ticket| match action {
        DesktopMenuAction::NewFolder | DesktopMenuAction::NewFile => matches!(&ticket.operation, DesktopMutation::Create { directory: path, kind } if Some(path) == directory.as_ref() && *kind == if action == DesktopMenuAction::NewFolder { NewEntry::Folder } else { NewEntry::File }),
        DesktopMenuAction::Trash | DesktopMenuAction::Rename | DesktopMenuAction::Open | DesktopMenuAction::OpenTerminal => target.as_ref().is_some_and(|target| ticket.operation.paths().contains(target)),
        _ => false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_and_trash_claims_continue_after_sixty_four_collisions() {
        let home = tempfile::tempdir().unwrap();
        for kind in [NewEntry::Folder, NewEntry::File] {
            let directory = home.path().join(kind.name());
            fs::create_dir(&directory).unwrap();
            for attempt in 0..64 {
                seeddesk_atomic_file::write(
                    directory.join(OsStr::from_bytes(&numbered_name(
                        kind.name().as_bytes(),
                        attempt,
                    ))),
                    b"kept",
                )
                .unwrap();
            }
            let entry = DesktopMutation::Create {
                directory: directory.clone(),
                kind,
            }
            .run()
            .unwrap()
            .unwrap();
            assert_eq!(entry.name, numbered_name(kind.name().as_bytes(), 64));
            assert!(directory.join(OsStr::from_bytes(&entry.name)).exists());
            fs::remove_file(
                directory.join(OsStr::from_bytes(&numbered_name(kind.name().as_bytes(), 4))),
            )
            .unwrap();
            assert_eq!(
                DesktopMutation::Create { directory, kind }
                    .run()
                    .unwrap()
                    .unwrap()
                    .name,
                numbered_name(kind.name().as_bytes(), 4)
            );
        }
        let files = home.path().join("files");
        let notes = home.path().join("info");
        fs::create_dir(&files).unwrap();
        fs::create_dir(&notes).unwrap();
        let name = b"byte\xff.tar.txt";
        for attempt in 0..64 {
            let taken = numbered_name(name, attempt);
            seeddesk_atomic_file::write(files.join(OsStr::from_bytes(&taken)), b"old").unwrap();
            let mut note = taken;
            note.extend_from_slice(b".trashinfo");
            seeddesk_atomic_file::write(notes.join(OsStr::from_bytes(&note)), b"old note").unwrap();
        }
        let path = home.path().join(OsStr::from_bytes(name));
        seeddesk_atomic_file::write(&path, b"new").unwrap();
        let operation = DesktopMutation::Trash {
            path: path.clone(),
            files: files.clone(),
            notes: notes.clone(),
            name: name.to_vec(),
            went: WallClockTime {
                year: 2026,
                month: 10,
                day: 11,
                hour: 1,
                minute: 2,
                second: 3,
            },
        };
        let mut calls = 0;
        operation
            .run_with(|from, to| {
                calls += 1;
                if calls == 1 {
                    seeddesk_atomic_file::write(to, b"raced").unwrap();
                }
                rename_without_replacing(from, to)
            })
            .unwrap();
        assert_eq!(calls, 2);
        let claimed = numbered_name(name, 64);
        let mut rolled_back = claimed.clone();
        rolled_back.extend_from_slice(b".trashinfo");
        assert!(!notes.join(OsStr::from_bytes(&rolled_back)).exists());
        assert_eq!(
            fs::read(files.join(OsStr::from_bytes(&claimed))).unwrap(),
            b"raced"
        );
        assert_eq!(
            fs::read(files.join(OsStr::from_bytes(&numbered_name(name, 65)))).unwrap(),
            b"new"
        );
        assert!(!path.exists());
        assert_eq!(
            fs::read(notes.join(OsStr::from_bytes(
                &[name.as_slice(), b".trashinfo"].concat()
            )))
            .unwrap(),
            b"old note"
        );
        // A real failure rolls back only its own note, retaining the source.
        seeddesk_atomic_file::write(&path, b"again").unwrap();
        assert!(operation
            .run_with(|_, _| Err(io::Error::from(io::ErrorKind::PermissionDenied)))
            .is_err());
        assert_eq!(fs::read(path).unwrap(), b"again");
    }
}
