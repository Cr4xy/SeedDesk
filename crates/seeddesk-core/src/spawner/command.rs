//! What a launch starts, in types that cannot name a descriptor number.
//!
//! A [`ChildCommand`] names its program by path or by an executable
//! descriptor ([`Program`]). Fixed descriptor protocols use named [`Slot`]s
//! through [`ChildValue::number`] and [`ChildValue::path`]. Variable-sized
//! collections use [`ChildValue::opened_number`], which pins each input at an
//! OS-assigned private descriptor. The spawner alone chooses those numbers:
//! a descriptor program runs through a copy it keeps at
//! [`SPAWNER_PRIVATE_FLOOR`] or above, where no slot can reach it, and the
//! child reports which of its own steps failed over a close-on-exec pipe.

use std::{
    ffi::{CString, OsStr, OsString},
    fs::File,
    io,
    marker::PhantomData,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::{ffi::OsStrExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output},
    sync::Arc,
};

pub use crate::descriptor_slots::{Slot, SlotRange, SPAWNER_PRIVATE_FLOOR};

pub enum Program<'a> {
    /// Looked up as `execvp` looks it up: a path, or a bare name on `PATH`.
    Path(PathBuf),
    /// An executable the launch holds open, so a replaced path cannot
    /// retarget it.
    Owned(OwnedFd),
    Borrowed(BorrowedFd<'a>),
}

impl Program<'_> {
    pub fn path(path: impl Into<PathBuf>) -> Self {
        Self::Path(path.into())
    }

    pub fn descriptor(&self) -> Option<BorrowedFd<'_>> {
        match self {
            Self::Path(_) => None,
            Self::Owned(fd) => Some(fd.as_fd()),
            Self::Borrowed(fd) => Some(*fd),
        }
    }

    pub fn describe(&self) -> String {
        let Some(fd) = self.descriptor() else {
            return match self {
                Self::Path(path) => path.display().to_string(),
                Self::Owned(_) | Self::Borrowed(_) => String::new(),
            };
        };
        match std::fs::read_link(in_process_path(fd.as_raw_fd())) {
            Ok(target) => format!("{} (held open)", target.display()),
            Err(_) => "a held-open executable".to_owned(),
        }
    }
}

impl<'a> From<&'a File> for Program<'a> {
    fn from(file: &'a File) -> Self {
        Self::Borrowed(file.as_fd())
    }
}

fn in_process_path(fd: RawFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{fd}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Text(OsString),
    Number(Slot),
    Path(Slot),
    DevicePath(Slot),
    Opened(PrivateDescriptor),
}

#[derive(Clone, Debug)]
struct PrivateDescriptor(Arc<OwnedFd>);
impl PartialEq for PrivateDescriptor {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_raw_fd() == other.0.as_raw_fd()
    }
}
impl Eq for PrivateDescriptor {}

/// One argument or environment value of a child: text, and where the value
/// names an inherited descriptor, that descriptor's slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildValue(Vec<Part>);

impl ChildValue {
    /// Name a pinned descriptor using an OS-assigned number in the spawner's
    /// private range. Unlike a fixed protocol slot, a collection of these is
    /// bounded only by the kernel's actual descriptor resources.
    pub fn opened_number(descriptor: BorrowedFd<'_>) -> io::Result<Self> {
        Ok(Self(vec![Part::Opened(PrivateDescriptor(Arc::new(
            above_slots(descriptor.as_raw_fd())?,
        )))]))
    }
    pub fn text(text: impl Into<OsString>) -> Self {
        Self(vec![Part::Text(text.into())])
    }

    /// The slot's number in the child, in decimal: `-wm 11`, `WAYLAND_SOCKET=10`.
    pub fn number(slot: Slot) -> Self {
        Self(vec![Part::Number(slot)])
    }

    /// The child's own `/proc/self/fd/<slot>`, for a program that opens what
    /// it was handed by path.
    pub fn path(slot: Slot) -> Self {
        Self(vec![Part::Path(slot)])
    }

    /// The child's `/dev/fd/<slot>`, for a program that recognizes a
    /// descriptor only spelled that way, as libfuse does a mount point.
    pub fn device_path(slot: Slot) -> Self {
        Self(vec![Part::DevicePath(slot)])
    }

    #[must_use]
    pub fn then(mut self, next: impl Into<ChildValue>) -> Self {
        self.0.extend(next.into().0);
        self
    }

    pub fn render(&self) -> OsString {
        let mut rendered = OsString::new();
        for part in &self.0 {
            match part {
                Part::Text(text) => rendered.push(text),
                Part::Number(slot) => rendered.push(slot.number().to_string()),
                Part::Path(slot) => rendered.push(in_process_path(slot.number())),
                Part::DevicePath(slot) => rendered.push(format!("/dev/fd/{}", slot.number())),
                Part::Opened(descriptor) => rendered.push(descriptor.0.as_raw_fd().to_string()),
            }
        }
        rendered
    }

    fn slots(&self) -> impl Iterator<Item = Slot> + '_ {
        self.0.iter().filter_map(|part| match part {
            Part::Text(_) | Part::Opened(_) => None,
            Part::Number(slot) | Part::Path(slot) | Part::DevicePath(slot) => Some(*slot),
        })
    }

    fn opened(&self) -> impl Iterator<Item = RawFd> + '_ {
        self.0.iter().filter_map(|part| match part {
            Part::Opened(descriptor) => Some(descriptor.0.as_raw_fd()),
            _ => None,
        })
    }
}

macro_rules! text_values {
    ($($source:ty),*) => {$(
        impl From<$source> for ChildValue {
            fn from(text: $source) -> Self {
                Self::text(text)
            }
        }
    )*};
}
text_values!(&str, String, &String, &OsStr, OsString, &OsString, &Path, PathBuf, &PathBuf);

/// A program, its arguments, its whole environment, its working directory
/// and the descriptors it inherits at their slots. The child's environment
/// is exactly what is set here: nothing of the parent's is passed on.
pub struct ChildCommand<'a> {
    program: Program<'a>,
    arguments: Vec<ChildValue>,
    environment: Vec<(OsString, ChildValue)>,
    directory: Option<PathBuf>,
    inherited: Vec<(BorrowedFd<'a>, Slot)>,
    kept: Vec<BorrowedFd<'a>>,
}

impl<'a> ChildCommand<'a> {
    pub fn new(program: impl Into<Program<'a>>) -> Self {
        Self {
            program: program.into(),
            arguments: Vec::new(),
            environment: Vec::new(),
            directory: None,
            inherited: Vec::new(),
            kept: Vec::new(),
        }
    }

    pub fn from_command(command: &Command) -> ChildCommand<'static> {
        let mut child = ChildCommand::new(Program::path(command.get_program()));
        child.args(command.get_args());
        for (key, value) in command.get_envs() {
            if let Some(value) = value {
                child.env(key, value);
            }
        }
        if let Some(directory) = command.get_current_dir() {
            child.current_dir(directory);
        }
        child
    }

    pub fn arg(&mut self, value: impl Into<ChildValue>) -> &mut Self {
        self.arguments.push(value.into());
        self
    }

    pub fn args<V: Into<ChildValue>>(&mut self, values: impl IntoIterator<Item = V>) -> &mut Self {
        self.arguments.extend(values.into_iter().map(Into::into));
        self
    }

    pub fn insert_args<V: Into<ChildValue>>(
        &mut self,
        index: usize,
        values: impl IntoIterator<Item = V>,
    ) -> io::Result<&mut Self> {
        if index > self.arguments.len() {
            return Err(invalid(
                "launch argument insertion is outside its original recipe".to_owned(),
            ));
        }
        self.arguments
            .splice(index..index, values.into_iter().map(Into::into));
        Ok(self)
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl Into<ChildValue>) -> &mut Self {
        let key = key.as_ref();
        self.environment.retain(|(existing, _)| existing != key);
        self.environment.push((key.to_owned(), value.into()));
        self
    }

    pub fn envs<K: AsRef<OsStr>, V: Into<ChildValue>>(
        &mut self,
        values: impl IntoIterator<Item = (K, V)>,
    ) -> &mut Self {
        for (key, value) in values {
            self.env(key, value);
        }
        self
    }

    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        let key = key.as_ref();
        self.environment.retain(|(existing, _)| existing != key);
        self
    }

    /// The directory the program starts in; `/` when none is named.
    pub fn current_dir(&mut self, directory: impl AsRef<Path>) -> &mut Self {
        self.directory = Some(directory.as_ref().to_owned());
        self
    }

    pub fn inherit(&mut self, descriptor: BorrowedFd<'a>, slot: Slot) -> &mut Self {
        self.inherited.push((descriptor, slot));
        self
    }

    /// Let the child hold `descriptor` open without telling it a number,
    /// such as a lock lease that lasts as long as the child: the spawner
    /// places it in its own range, above every slot.
    pub fn keep(&mut self, descriptor: BorrowedFd<'a>) -> &mut Self {
        self.kept.push(descriptor);
        self
    }

    pub fn set_program(&mut self, program: impl Into<Program<'a>>) -> &mut Self {
        self.program = program.into();
        self
    }

    pub fn program(&self) -> &Program<'a> {
        &self.program
    }

    pub fn rendered_arguments(&self) -> Vec<OsString> {
        self.arguments.iter().map(ChildValue::render).collect()
    }

    pub fn rendered_environment(&self) -> Vec<(OsString, OsString)> {
        self.environment
            .iter()
            .map(|(key, value)| (key.clone(), value.render()))
            .collect()
    }

    pub fn directory(&self) -> Option<&Path> {
        self.directory.as_deref()
    }

    pub fn inherited_slots(&self) -> impl Iterator<Item = Slot> + '_ {
        self.inherited.iter().map(|(_, slot)| *slot)
    }

    fn validate(&self) -> io::Result<()> {
        for (index, (_, slot)) in self.inherited.iter().enumerate() {
            if self.inherited[..index]
                .iter()
                .any(|(_, earlier)| earlier == slot)
            {
                return Err(invalid(format!("the launch hands over {slot:?} twice")));
            }
        }
        let named = self
            .arguments
            .iter()
            .chain(self.environment.iter().map(|(_, value)| value))
            .flat_map(ChildValue::slots);
        for slot in named {
            if !self
                .inherited
                .iter()
                .any(|(_, inherited)| *inherited == slot)
            {
                return Err(invalid(format!(
                    "the launch names {slot:?} to its program without handing it over"
                )));
            }
        }
        Ok(())
    }

    /// Prepare a standard `Command` outside desktop session launch groups; configure stdio, process
    /// group, or session via `Prepared::command`, then start with `Prepared::spawn` or
    /// `Prepared::output` to place descriptors and report step errors.
    pub fn prepare(&self) -> io::Result<Prepared<'_>> {
        Prepared::new(self, None)
    }

    /// Prepare the original launch inside an already admitted, pinned group.
    /// This creates no session or process group and requests no admission.
    pub fn prepare_in_group<'b>(
        &'b self,
        procs: BorrowedFd<'b>,
        path: &Path,
    ) -> io::Result<Prepared<'b>> {
        Prepared::new(self, Some((procs, path)))
    }
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// The steps a child takes between fork and exec, in order. The child sends
/// the step it failed in, with its errno, over the launch's report pipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Step {
    JoinGroup = 1,
    PlaceDescriptors = 2,
    ChangeDirectory = 3,
    Execute = 4,
    AdmitExecution = 5,
    RestoreDescriptorLimit = 6,
}

impl Step {
    fn from_code(code: u8) -> Option<Self> {
        [
            Self::JoinGroup,
            Self::PlaceDescriptors,
            Self::ChangeDirectory,
            Self::Execute,
            Self::AdmitExecution,
            Self::RestoreDescriptorLimit,
        ]
        .into_iter()
        .find(|step| *step as u8 == code)
    }

    fn describe(self) -> &'static str {
        match self {
            Self::JoinGroup => "joining the launch group failed",
            Self::PlaceDescriptors => "placing the inherited descriptors failed",
            Self::ChangeDirectory => "entering the working directory failed",
            Self::Execute => "executing the program failed",
            Self::AdmitExecution => "the admitted execution barrier failed",
            Self::RestoreDescriptorLimit => "restoring the login's descriptor limit failed",
        }
    }
}

/// One report record: the step, then its errno in native byte order.
const RECORD: usize = 5;

/// A launch ready to fork: the command, and everything the child needs
/// before exec made and held here, so the child's work between fork and exec
/// allocates nothing and makes only async-signal-safe calls.
///
/// The child executes the program itself and reports a failure only over
/// the launch's own pipe, kept in the spawner's range: the standard library
/// reports exec errors over a pipe of its own made at the lowest free
/// number, which placing a slot can overwrite, so nothing is ever handed back
/// to it once the descriptors are placed.
pub struct Prepared<'a> {
    command: Command,
    program: String,
    directory: PathBuf,
    child: Option<Placement>,
    _program_copy: Option<OwnedFd>,
    reader: OwnedFd,
    writer: OwnedFd,
    after_group: Vec<Box<dyn FnMut() -> io::Result<()> + Send + Sync>>,
    _inherited: PhantomData<&'a ()>,
}

/// What the child's work between fork and exec reads, made just before
/// the fork from the command as it then stands.
struct ChildState {
    group: Option<RawFd>,
    maps: Vec<(RawFd, RawFd)>,
    kept: Vec<RawFd>,
    opened: Vec<RawFd>,
    scratch: Vec<RawFd>,
    /// None where [`Prepared::command`] named a directory, which the
    /// standard library enters itself.
    directory: Option<CString>,
    report: RawFd,
    program: CString,
    _arguments: Vec<CString>,
    _environment: Vec<CString>,
    argv: Vec<*const libc::c_char>,
    envp: Vec<*const libc::c_char>,
    /// Exec replaces this process rather than a forked child.
    in_place: bool,
    after_group: Vec<Box<dyn FnMut() -> io::Result<()> + Send + Sync>>,
}

struct Placement {
    group: Option<RawFd>,
    maps: Vec<(RawFd, RawFd)>,
    kept: Vec<RawFd>,
    opened: Vec<RawFd>,
    report: RawFd,
}

// SAFETY: `argv` and `envp` point into the CStrings this same value owns,
// whose buffers do not move when it does; nothing else reads them.
unsafe impl Send for ChildState {}
// SAFETY: as above; the child reads them only after the fork.
unsafe impl Sync for ChildState {}

fn text(bytes: &[u8], what: &str) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| invalid(format!("the launch's {what} contains a zero byte")))
}

fn pointers(values: &[CString]) -> Vec<*const libc::c_char> {
    values
        .iter()
        .map(|value| value.as_ptr())
        .chain([std::ptr::null()])
        .collect()
}

extern "C" {
    static mut environ: *const *const libc::c_char;
}

impl<'a> Prepared<'a> {
    /// `group` is a launch group's open `cgroup.procs`, which the child
    /// joins first, and its path.
    pub(super) fn new(
        launch: &'a ChildCommand<'_>,
        group: Option<(BorrowedFd<'a>, &Path)>,
    ) -> io::Result<Self> {
        launch.validate()?;
        // A descriptor program runs through a copy in the spawner's own
        // range: no slot is placed there, so the child still holds the
        // executable when exec looks it up.
        let program_copy = launch
            .program
            .descriptor()
            .map(|fd| above_slots(fd.as_raw_fd()))
            .transpose()?;
        let program_name = match (&launch.program, &program_copy) {
            (_, Some(copy)) => in_process_path(copy.as_raw_fd()),
            (Program::Path(path), None) => path.clone(),
            _ => unreachable!(),
        };
        let arguments = launch.rendered_arguments();
        let environment = launch.rendered_environment();
        let mut command = Command::new(&program_name);
        command
            .args(&arguments)
            .env_clear()
            .envs(environment.iter().cloned());
        // A program that names no directory starts in `/`, never in whatever
        // directory the parent stands in.
        let directory = launch
            .directory
            .clone()
            .unwrap_or_else(|| PathBuf::from("/"));
        let (reader, writer) = report_pipe()?;
        // In the spawner's range too: placing a slot cannot close it.
        let writer = above_slots(writer.as_raw_fd())?;
        let maps: Vec<_> = launch
            .inherited
            .iter()
            .map(|(fd, slot)| (fd.as_raw_fd(), slot.number()))
            .collect();
        let described = match group {
            Some((_, path)) => format!("{} in {}", launch.program.describe(), path.display()),
            None => launch.program.describe(),
        };
        Ok(Self {
            command,
            program: described,
            directory,
            child: Some(Placement {
                group: group.map(|(group, _)| group.as_raw_fd()),
                maps,
                kept: launch.kept.iter().map(AsRawFd::as_raw_fd).collect(),
                opened: launch
                    .arguments
                    .iter()
                    .chain(launch.environment.iter().map(|(_, value)| value))
                    .flat_map(ChildValue::opened)
                    .collect(),
                report: writer.as_raw_fd(),
            }),
            _program_copy: program_copy,
            reader,
            writer,
            after_group: Vec::new(),
            _inherited: PhantomData,
        })
    }

    /// Access the `Command` to configure stdio, process group, session, or extra args/env
    /// (evaluated when the launch starts).
    /// Any `pre_exec` work added here runs before the launch's own steps.
    pub fn command(&mut self) -> &mut Command {
        &mut self.command
    }

    /// Add a barrier after the child joins its group, before descriptor
    /// placement and exec. All captured storage is prepared before fork.
    ///
    /// # Safety
    /// The callback runs after fork and must obey `CommandExt::pre_exec`'s
    /// allocation and async-signal-safety requirements.
    pub unsafe fn pre_exec_after_group<F>(&mut self, callback: F)
    where
        F: FnMut() -> io::Result<()> + Send + Sync + 'static,
    {
        self.after_group.push(Box::new(callback));
    }

    pub fn spawn(mut self) -> io::Result<Child> {
        self.install(false)?;
        let started = self.command.spawn();
        drop(self.writer);
        let mut child = match started {
            Ok(child) => child,
            // Only work before the launch's own steps hands its errno back
            // through the standard library.
            Err(error) => return Err(describe(&self.program, &self.directory, None, error)),
        };
        // Exec closes the child's end of the report; a failed step sends its
        // record and ends the child. Other forks hold the end only until they
        // exec, as the standard library's own report pipe is held.
        match receive(&self.reader, true) {
            None => Ok(child),
            Some((step, errno)) => {
                let _ = child.wait();
                Err(describe(
                    &self.program,
                    &self.directory,
                    Some(step),
                    io::Error::from_raw_os_error(errno),
                ))
            }
        }
    }

    /// Start while retaining even an exec-failed child's wait status. The
    /// original parent records that status durably before reaping it. A
    /// reported step failure accompanies the child instead of consuming it.
    pub fn spawn_retained(mut self) -> io::Result<(Child, Option<io::Error>)> {
        self.install(false)?;
        let started = self.command.spawn();
        drop(self.writer);
        let child =
            started.map_err(|error| describe(&self.program, &self.directory, None, error))?;
        let failure = receive(&self.reader, true).map(|(step, errno)| {
            describe(
                &self.program,
                &self.directory,
                Some(step),
                io::Error::from_raw_os_error(errno),
            )
        });
        Ok((child, failure))
    }

    pub fn output(mut self) -> io::Result<Output> {
        self.install(false)?;
        let finished = self.command.output();
        drop(self.writer);
        let output =
            finished.map_err(|error| describe(&self.program, &self.directory, None, error))?;
        // The child has ended: what it sent, if anything, is in the pipe.
        match receive(&self.reader, false) {
            None => Ok(output),
            Some((step, errno)) => Err(describe(
                &self.program,
                &self.directory,
                Some(step),
                io::Error::from_raw_os_error(errno),
            )),
        }
    }

    /// Replace this process with the program (`execve`-style), returning only on a failed step.
    /// Steps run in-process, so after a failure the inherited descriptors remain placed at their
    /// target slots.
    pub fn exec(mut self) -> io::Error {
        if let Err(error) = self.install(true) {
            return error;
        }
        let error = self.command.exec();
        drop(self.writer);
        let step = receive(&self.reader, false);
        describe(
            &self.program,
            &self.directory,
            step.map(|(step, _)| step),
            error,
        )
    }

    fn child_state(&mut self, placement: Placement, in_place: bool) -> io::Result<ChildState> {
        let program = text(self.command.get_program().as_bytes(), "program")?;
        let arguments = std::iter::once(Ok(program.clone()))
            .chain(
                self.command
                    .get_args()
                    .map(|argument| text(argument.as_bytes(), "argument")),
            )
            .collect::<io::Result<Vec<_>>>()?;
        // The environment was cleared in `new`, so the child's is exactly
        // what the command sets.
        let environment = self
            .command
            .get_envs()
            .filter_map(|(key, value)| value.map(|value| (key, value)))
            .map(|(key, value)| {
                let mut entry = key.as_bytes().to_vec();
                entry.push(b'=');
                entry.extend_from_slice(value.as_bytes());
                text(&entry, "environment")
            })
            .collect::<io::Result<Vec<_>>>()?;
        let directory = match self.command.get_current_dir() {
            Some(_) => None,
            None => Some(text(
                self.directory.as_os_str().as_bytes(),
                "working directory",
            )?),
        };
        Ok(ChildState {
            group: placement.group,
            scratch: vec![-1; placement.maps.len()],
            maps: placement.maps,
            kept: placement.kept,
            opened: placement.opened,
            directory,
            report: placement.report,
            program,
            argv: pointers(&arguments),
            envp: pointers(&environment),
            _arguments: arguments,
            _environment: environment,
            in_place,
            after_group: std::mem::take(&mut self.after_group),
        })
    }

    fn install(&mut self, in_place: bool) -> io::Result<()> {
        let Some(placement) = self.child.take() else {
            return Ok(());
        };
        let mut state = self.child_state(placement, in_place)?;
        // SAFETY: only async-signal-safe system calls, execvp included as
        // the standard library itself calls it after fork, on numbers and
        // buffers made before the fork; constructing an OS io::Error
        // allocates nothing.
        unsafe {
            self.command.pre_exec(move || {
                let failed = |state: &ChildState, step: Step, errno: i32| {
                    send(state.report, step, errno);
                    if state.in_place {
                        io::Error::from_raw_os_error(errno)
                    } else {
                        // Never back to the standard library, whose report
                        // pipe a placed slot may now stand on.
                        libc::_exit(127)
                    }
                };
                let errno = || io::Error::last_os_error().raw_os_error().unwrap_or(0);
                if let Some(group) = state.group {
                    if libc::write(group, b"0".as_ptr().cast(), 1) != 1 {
                        return Err(failed(&state, Step::JoinGroup, errno()));
                    }
                }
                for callback in &mut state.after_group {
                    if let Err(error) = callback() {
                        return Err(failed(
                            &state,
                            Step::AdmitExecution,
                            error.raw_os_error().unwrap_or(libc::EIO),
                        ));
                    }
                }
                if let Err(error) = remap_descriptors(&state.maps, &mut state.scratch, &state.kept)
                {
                    return Err(failed(
                        &state,
                        Step::PlaceDescriptors,
                        error.raw_os_error().unwrap_or(0),
                    ));
                }
                for descriptor in &state.opened {
                    let flags = libc::fcntl(*descriptor, libc::F_GETFD);
                    if flags < 0
                        || libc::fcntl(*descriptor, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0
                    {
                        return Err(failed(&state, Step::PlaceDescriptors, errno()));
                    }
                }
                if let Some(directory) = &state.directory {
                    if libc::chdir(directory.as_ptr()) != 0 {
                        return Err(failed(&state, Step::ChangeDirectory, errno()));
                    }
                }
                // Must run last: parent may hold source FDs above the restored descriptor limit.
                if let Err(error) = crate::descriptor_limit::restore_ordinary() {
                    return Err(failed(
                        &state,
                        Step::RestoreDescriptorLimit,
                        error.raw_os_error().unwrap_or(0),
                    ));
                }
                // As the standard library does: execvp finds a bare name on
                // the child's own PATH.
                environ = state.envp.as_ptr();
                libc::execvp(state.program.as_ptr(), state.argv.as_ptr());
                Err(failed(&state, Step::Execute, errno()))
            });
        }
        Ok(())
    }
}

/// The record the child sent, if any. `wait` waits until the child has
/// sent one or every copy of the write end is closed.
fn receive(reader: &OwnedFd, wait: bool) -> Option<(Step, i32)> {
    let mut record = [0u8; RECORD];
    let mut received = 0;
    while received < RECORD {
        // SAFETY: read into the unfilled rest of `record`.
        let count = unsafe {
            libc::read(
                reader.as_raw_fd(),
                record[received..].as_mut_ptr().cast(),
                RECORD - received,
            )
        };
        match count {
            0 => break,
            count if count > 0 => received += count as usize,
            _ => {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if !wait || error.kind() != io::ErrorKind::WouldBlock {
                    break;
                }
                let mut ready = libc::pollfd {
                    fd: reader.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one pollfd that lives across the call.
                unsafe { libc::poll(&mut ready, 1, -1) };
            }
        }
    }
    let errno = i32::from_ne_bytes(record[1..].try_into().unwrap());
    (received == RECORD)
        .then(|| Step::from_code(record[0]))
        .flatten()
        .map(|step| (step, errno))
}

fn describe(program: &str, directory: &Path, step: Option<Step>, error: io::Error) -> io::Error {
    let what = step.map_or(
        "the child failed before the launch's own steps",
        Step::describe,
    );
    io::Error::new(
        error.kind(),
        format!(
            "start {program} from {}: {what}: {error}",
            directory.display()
        ),
    )
}

fn send(report: RawFd, step: Step, errno: i32) {
    let mut record = [0u8; RECORD];
    record[0] = step as u8;
    record[1..].copy_from_slice(&errno.to_ne_bytes());
    // SAFETY: write is async-signal-safe and reads only `record`.
    unsafe { libc::write(report, record.as_ptr().cast(), RECORD) };
}

/// Install inherited descriptors between fork and exec without allocating (`scratch` is
/// pre-allocated): copy sources into the spawner's range first so colliding mappings cannot clobber
/// needed fds.
/// Each `kept` fd also gets an inheritable copy at a free number in the spawner's range.
fn remap_descriptors(
    maps: &[(RawFd, RawFd)],
    scratch: &mut [RawFd],
    kept: &[RawFd],
) -> io::Result<()> {
    for (copy, &(source, _)) in scratch.iter_mut().zip(maps) {
        // SAFETY: fcntl is async-signal-safe and reads no memory.
        *copy = unsafe { libc::fcntl(source, libc::F_DUPFD_CLOEXEC, SPAWNER_PRIVATE_FLOOR) };
        if *copy < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    // A kept source can also be a named target; save it before placing targets.
    for &descriptor in kept {
        // SAFETY: as above; the copy is not close-on-exec.
        if unsafe { libc::fcntl(descriptor, libc::F_DUPFD, SPAWNER_PRIVATE_FLOOR) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    for (&copy, &(_, target)) in scratch.iter().zip(maps) {
        // SAFETY: dup2 is async-signal-safe; it clears close-on-exec on the
        // target only.
        if unsafe { libc::dup2(copy, target) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn above_slots(fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: fcntl reads no memory; a new descriptor is owned only here.
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, SPAWNER_PRIVATE_FLOOR) };
    if copy < 0 {
        let error = io::Error::last_os_error();
        return Err(io::Error::new(
            error.kind(),
            format!("keep a launch's descriptor clear of the inherited slots: {error}"),
        ));
    }
    // SAFETY: fcntl just returned this descriptor, owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(copy) })
}

/// The child's step report: close-on-exec at both ends, so a successful
/// exec closes the child's end, and non-blocking, so reading what a failed
/// child sent never waits.
fn report_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut ends = [-1; 2];
    // SAFETY: pipe2 writes two new descriptors into `ends`.
    if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe2 just returned both descriptors, owned by nobody else.
    Ok(unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) })
}

#[cfg(test)]
#[path = "command_tests.rs"]
mod tests;
