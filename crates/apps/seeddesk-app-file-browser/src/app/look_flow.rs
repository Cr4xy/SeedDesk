//! Quick-look preview dialog opened by Space via crate::preview::look; refuses key-named files and
//! never spawns external programs.
//! Shows nothing until rendered and drops replies whose file is no longer selected.
use super::*;
use crate::picture::Picture;

impl App {
    pub(crate) fn look_available(&self) -> bool {
        self.dialog.is_none()
            && !self.in_trash()
            && (!self.projected_root() || self.remote_readable_path(&self.directory))
            && self
                .single_selection()
                .is_some_and(|entry| entry.kind == files::Kind::File)
    }

    pub(super) fn begin_look(&mut self) -> bool {
        if !self.look_available() {
            return false;
        }
        let entry = self.single_selection().cloned().expect("one chosen file");
        let stamp = Stamp::of(&entry);
        self.pending_look = Some(stamp.clone());
        self.preview_jobs.push(preview::Job {
            stamp,
            generation: self.generation.load(Ordering::Relaxed),
            look: true,
        });
        true
    }

    pub(super) fn looked(&mut self, made: preview::Made) -> bool {
        if self.pending_look.as_ref() != Some(&made.stamp)
            || made.generation != self.generation.load(Ordering::Relaxed)
        {
            return false;
        }
        self.pending_look = None;
        if self.dialog.is_some() {
            return false;
        }
        let Some(entry) = self
            .single_selection()
            .filter(|entry| entry.path == made.stamp.path)
            .cloned()
        else {
            return false;
        };
        // Video looks reuse the cached thumbnail frame when Preview::Nothing is returned.
        let preview = match made.preview {
            Preview::Nothing => match self.previews.get(&made.stamp) {
                Some(Preview::Picture(picture)) => Preview::Picture(Arc::clone(picture)),
                _ => Preview::Nothing,
            },
            other => other,
        };
        self.show_look(&entry, preview);
        true
    }

    fn show_look(&mut self, entry: &Entry, preview: Preview) {
        let (date, size) = self.entry_date_and_size(entry);
        let args = [("size", size.as_str()), ("date", date.as_str())];
        let (picture, message): (Option<Arc<Picture>>, ui::Presented) = match preview {
            Preview::Picture(picture) => {
                let shape = format!("{} \u{d7} {}", picture.width(), picture.height());
                (
                    Some(picture),
                    ui::owned(
                        "look.picture",
                        &[("size", &size), ("date", &date), ("shape", &shape)],
                    )
                    .into(),
                )
            }
            Preview::Lines(lines) => (
                None,
                ui::Presented::with_detail(ui::owned("look.details", &args), lines.join("\n")),
            ),
            Preview::Withheld => (None, ui::owned("look.withheld", &args).into()),
            Preview::Nothing => (None, ui::owned("look.nothing", &args).into()),
        };
        self.dialog = Some(
            Dialog::new(
                DialogKind::Look {
                    path: entry.path.clone(),
                    picture,
                },
                entry.name.clone(),
                message,
            )
            .confirming(ui::key("Open"))
            .cancelling(ui::key("Close")),
        );
    }

    pub(super) fn confirm_look(&mut self) -> bool {
        if !self
            .dialog
            .as_ref()
            .is_some_and(|dialog| matches!(dialog.kind, DialogKind::Look { .. }))
        {
            return false;
        }
        self.dialog = None;
        self.open_selection();
        true
    }

    pub(super) fn look_key(&mut self, key: Key, text: Option<&str>) -> bool {
        let space = key == Key::Space || (key == Key::Character && text == Some(" "));
        if space
            && self
                .dialog
                .as_ref()
                .is_some_and(|dialog| matches!(dialog.kind, DialogKind::Look { .. }))
        {
            self.dialog = None;
            return true;
        }
        false
    }

    pub(crate) fn look_picture(&self) -> Option<&Arc<Picture>> {
        match &self.dialog.as_ref()?.kind {
            DialogKind::Look { picture, .. } => picture.as_ref(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{plain, render_pixels, seeded_app, Directory};

    #[track_caller]
    fn window(files: &[(&str, &[u8])]) -> (Directory, App) {
        let (home, mut app) = seeded_app("look", &[], files);
        app.resized(crate::theme::INITIAL_WIDTH, crate::theme::INITIAL_HEIGHT);
        (home, app)
    }

    #[track_caller]
    fn choose(app: &mut App, name: &str) {
        let index = app.row_index_of(name);
        app.land_on(index);
    }

    fn space(app: &mut App) -> bool {
        app.press_char(plain(), " ")
    }

    #[test]
    fn space_shows_a_text_file_larger_and_space_puts_it_away() {
        let (_home, mut app) = window(&[("notes.txt", b"first line\nsecond line\n")]);
        choose(&mut app, "notes.txt");
        assert!(space(&mut app));
        assert!(app.dialog.is_none(), "nothing stands before it is made");
        app.work_now();
        let dialog = app.dialog.as_ref().expect("the look");
        assert!(matches!(
            dialog.kind,
            DialogKind::Look { picture: None, .. }
        ));
        assert_eq!(dialog.title, "notes.txt");
        assert!(dialog.message.contains("second line"), "{}", dialog.message);
        assert!(app.filter.is_empty(), "Space typed nothing into the filter");
        assert!(space(&mut app));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn a_picture_is_decoded_larger_than_its_tile_and_keeps_its_shape() {
        let (width, height) = (600u32, 300u32);
        let rgba = vec![200u8; (width * height * 4) as usize];
        let png = crate::png::encode(width, height, &rgba).unwrap();
        let (_home, mut app) = window(&[("wide.png", &png)]);
        choose(&mut app, "wide.png");
        assert!(space(&mut app));
        app.work_now();
        let picture = app.look_picture().expect("a picture");
        assert_eq!((picture.width(), picture.height()), (600, 300));
        assert!(app.dialog.as_ref().unwrap().message.contains("600"));
        let _ = render_pixels(&app, false);
    }

    #[test]
    fn a_file_named_as_a_key_is_never_read_and_an_answer_for_another_file_is_dropped() {
        let (_home, mut app) = window(&[("id_ed25519", b"secret"), ("plain.txt", b"text")]);
        choose(&mut app, "id_ed25519");
        assert!(space(&mut app));
        app.work_now();
        let dialog = app.dialog.as_ref().expect("the look");
        assert!(!dialog.message.contains("secret"), "{}", dialog.message);
        app.dialog = None;
        choose(&mut app, "plain.txt");
        assert!(space(&mut app));
        choose(&mut app, "id_ed25519");
        app.work_now();
        assert!(app.dialog.is_none(), "the answer was for the other file");
    }
}
