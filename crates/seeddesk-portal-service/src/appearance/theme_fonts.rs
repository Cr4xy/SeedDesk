//! The faces a theme names, installed where programs that find faces through
//! fontconfig look for them, so a GTK program told the theme's font by name
//! sets its words in it.
//!
//! SeedDesk draws its own text from faces compiled into every program, which
//! no other program can see. A theme naming a face the system does not
//! provide — Orbitron, Space Grotesk, Cabin, JetBrains Mono — has those files,
//! with the license each is offered under, written to
//! `~/.local/share/fonts/SeedDesk-<digest>/` the way the generated GTK theme
//! is written (`super::generated`): content-addressed, whole, marked, and
//! every earlier directory SeedDesk wrote there retired. A theme naming none,
//! Original among them, writes nothing and retires what an earlier theme
//! left. Fontconfig scans that directory itself: a program started after it
//! is in place finds the faces with no cache rebuilt, because the new
//! directory leaves the cache of the one holding it out of date.
//!
//! The portal's `font-name` and `monospace-font-name` and XSETTINGS'
//! `Gtk/FontName` name a theme's face only once its directory is in place,
//! because a toolkit told a family it cannot find falls back to another and
//! does not look again. `org.gnome.fontconfig`'s `serial` and
//! `Fontconfig/Timestamp` change with every installation, which is what
//! tells a GTK program already running to read fontconfig again.
//!
//! Installation runs off the desktop thread, and only an activated generation
//! starts it; portal processes only read.

use super::generated::{self, Kind};
use seeddesk_ui::appearance::theme::{self, Face, FaceRole, Theme};
use seeddesk_ui::appearance::Snapshot;
use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
};

const MARKER: &str = "X-SeedDesk-Generated=true";
const MARKER_FILE: &str = "SeedDesk.txt";
const MARKER_TEXT: &str = "SeedDesk installed these faces for the programs it launches, because the theme it draws names them. It removes them once no theme it draws names them.\nX-SeedDesk-Generated=true\n";

const KIND: Kind = Kind {
    prefix: "SeedDesk-",
    scratch: ".seeddesk-fonts-",
    marker_file: MARKER_FILE,
    marker: MARKER,
};

struct Generated {
    name: String,
    files: Vec<generated::File<'static>>,
}

fn generated(theme: &Theme) -> Option<Generated> {
    let faces = theme.typography.faces.installed();
    if faces.is_empty() {
        return None;
    }
    let mut files = vec![(MARKER_FILE, MARKER_TEXT.as_bytes())];
    for file in faces
        .iter()
        .copied()
        .filter_map(Face::installed_files)
        .flatten()
    {
        files.push((file.name, file.bytes));
    }
    // The files are the faces' own compiled-in bytes, so the faces decide
    // the name; a portal asking several times a second hashes them once.
    let name = NAMES.with(|names| {
        names
            .borrow_mut()
            .entry(faces)
            .or_insert_with(|| KIND.name(&files))
            .clone()
    });
    Some(Generated { name, files })
}

thread_local! {
    static NAMES: RefCell<HashMap<Vec<Face>, String>> = RefCell::new(HashMap::new());
}

/// Where fontconfig looks for a person's own faces.
fn directory(home: &Path) -> PathBuf {
    home.join(".local/share/fonts")
}

fn install(home: &Path, theme: &Theme) -> io::Result<Option<String>> {
    let root = directory(home);
    let wanted = generated(theme);
    if let Some(wanted) = &wanted {
        KIND.install(&root, &wanted.name, &wanted.files)?;
    }
    // A failed cleanup must not hide complete, readable new faces.
    if let Err(error) = KIND.retire(&root, wanted.as_ref().map(|wanted| wanted.name.as_str())) {
        eprintln!("theme_fonts_cleanup_failed kind={:?}", error.kind());
    }
    Ok(wanted.map(|wanted| wanted.name))
}

/// The directory `theme`'s faces are installed in under `home`, when it is in
/// place: the portal's read-only check, which can neither install nor retire.
pub fn installed_for(theme: &Theme, home: Option<&Path>) -> Option<String> {
    let wanted = generated(theme)?;
    generated::present(&directory(home?).join(&wanted.name), &wanted.files).then_some(wanted.name)
}

/// Derives a fontconfig serial from the installed directory digest so every installation changes
/// it, returning fontconfig's default 0 when none is installed.
pub fn serial(installed: Option<&str>) -> i32 {
    installed
        .and_then(|name| name.strip_prefix(KIND.prefix))
        .and_then(|digest| u64::from_str_radix(digest, 16).ok())
        .map_or(0, |digest| {
            i32::try_from(digest & 0x7fff_ffff)
                .unwrap_or(i32::MAX)
                .max(1)
        })
}

fn installed_face(snapshot: &Snapshot, role: FaceRole, installed: bool) -> Option<&'static str> {
    let face = snapshot.face(role);
    installed
        .then(|| face.installed_files().and(face.font_name()))
        .flatten()
}

pub fn interface_font_name(snapshot: &Snapshot, installed: bool) -> &'static str {
    installed_face(snapshot, FaceRole::Interface, installed).unwrap_or_else(|| {
        match snapshot.interface_font() {
            seeddesk_ui::appearance::InterfaceFont::Original => "Sans",
            font => font.label(),
        }
    })
}

pub fn monospace_font_name(snapshot: &Snapshot, installed: bool) -> &'static str {
    installed_face(snapshot, FaceRole::Monospace, installed)
        .unwrap_or_else(|| snapshot.monospace_font().label())
}

struct Job {
    theme: Arc<Theme>,
    result: mpsc::Receiver<io::Result<Option<String>>>,
}

#[derive(Default)]
struct Publication {
    theme: Option<Arc<Theme>>,
    installed: Option<String>,
    job: Option<Job>,
}

impl Publication {
    /// The directory in place for `theme`: nothing until the installation
    /// for that very theme has finished.
    fn installed(&self, theme: &Theme) -> Option<&str> {
        self.installed.as_deref().filter(|_| {
            self.theme
                .as_deref()
                .is_some_and(|held| std::ptr::eq(held, theme) || held == theme)
        })
    }

    fn complete(&mut self) {
        let Some(job) = &self.job else {
            return;
        };
        match job.result.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return,
            Ok(Ok(installed)) => self.installed = installed,
            Ok(Err(error)) => {
                self.installed = None;
                eprintln!("theme_fonts_unavailable kind={:?}", error.kind());
            }
            Err(mpsc::TryRecvError::Disconnected) => self.installed = None,
        }
        self.theme = Some(Arc::clone(&job.theme));
        self.job = None;
    }
}

thread_local! {
    static PUBLICATION: RefCell<Publication> = RefCell::new(Publication::default());
}

pub fn active() -> Option<String> {
    let theme = theme::current();
    PUBLICATION.with(|held| held.borrow().installed(&theme).map(str::to_owned))
}

/// Call only on active Key/Event requests, never candidate restoration; returns whether installed
/// path changed for XSETTINGS.
pub fn refresh(home: Option<&Path>) -> bool {
    let Some(home) = home else {
        return false;
    };
    let theme = theme::current();
    PUBLICATION.with(|held| {
        let mut publication = held.borrow_mut();
        let before = publication.installed(&theme).map(str::to_owned);
        publication.complete();
        if publication.job.is_none() && publication.theme.as_deref() != Some(theme.as_ref()) {
            let (send, result) = mpsc::channel();
            let home = home.to_owned();
            let written = Arc::clone(&theme);
            match std::thread::Builder::new()
                .name("theme-fonts".into())
                .spawn(move || {
                    let _ = send.send(install(&home, &written));
                }) {
                Ok(_) => {
                    publication.job = Some(Job {
                        theme: Arc::clone(&theme),
                        result,
                    });
                }
                Err(error) => {
                    publication.theme = Some(Arc::clone(&theme));
                    publication.installed = None;
                    eprintln!("theme_fonts_unavailable kind=spawn error={error}");
                }
            }
        }
        before.as_deref() != publication.installed(&theme)
    })
}

#[cfg(test)]
#[path = "theme_fonts_tests.rs"]
mod tests;
