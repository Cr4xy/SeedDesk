//! **Export as JPEG**: the panel that asks how the copy is made before File Explorer asks where it
//! goes. The copy is of the picture as it is seen when the panel opens, so nothing has to be put
//! down for it and giving the panel up leaves everything as it was.

use std::path::PathBuf;

use seeddesk_app_documents::document::{self, save_order::Publication};
use seeddesk_app_services::{file_question, files};
use seeddesk_app_widgets::number_field::NumberField;

use super::{App, Command, Dialog, FileChoice, Panel};
use crate::exports::{Encoding, Source};
use crate::formats;
use crate::image::{self, Image};
use crate::messages::{self, Notice};

/// Clean to the eye, at a fraction of the size the finest quality takes.
pub const JPEG_QUALITY: u8 = 85;
/// From small enough to send to crisp enough for writing.
pub const QUALITIES: [u8; 3] = [65, 85, 95];

/// What shows where the picture lets through what is under it, which a JPEG cannot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matte {
    White,
    Secondary,
}

impl Matte {
    pub const ALL: [Self; 2] = [Self::White, Self::Secondary];

    pub fn label(self) -> &'static str {
        messages::text(match self {
            Self::White => "White",
            Self::Secondary => "Second colour",
        })
    }
}

/// How large the file will be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Estimate {
    /// Being worked out, and what it came to before the last change.
    Working(Option<u64>),
    Known(u64),
    Failed,
}

/// The picture as it is seen, and which version of the document that is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shown {
    image: Image,
    source: Source,
}

/// A copy that only needs to be told where it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    shown: Shown,
    encoding: Encoding,
}

#[derive(Clone, Debug)]
pub struct ExportDraft {
    shown: Shown,
    /// Whether the background shows anywhere, and so whether it is asked for.
    pub see_through: bool,
    pub matte: Matte,
    /// The second colour as it was when the panel opened.
    secondary: u32,
    pub estimate: Estimate,
    /// The request the estimate answers, and how it was to be made.
    asked: Option<(u64, Encoding)>,
}

impl ExportDraft {
    /// The colour behind the picture. A second colour that is itself see-through lies on white,
    /// as paper would show it.
    pub fn colour(&self, matte: Matte) -> u32 {
        match matte {
            Matte::White => image::WHITE,
            Matte::Secondary => image::blend(image::WHITE, self.secondary, 1.0),
        }
    }

    fn encoding(&self, quality: u8) -> Encoding {
        let [_, red, green, blue] = self.colour(self.matte).to_be_bytes();
        Encoding {
            quality,
            background: [red, green, blue],
        }
    }

    /// What the panel says of the file's size.
    pub fn size_words(&self) -> String {
        let size = |bytes: &u64| seeddesk_app_storage::formatting::size(*bytes);
        match &self.estimate {
            Estimate::Known(bytes) => {
                messages::format("File size: about {size}", &[("size", &size(bytes))])
            }
            Estimate::Working(Some(bytes)) => messages::format(
                "File size: about {size}, being worked out again…",
                &[("size", &size(bytes))],
            ),
            Estimate::Working(None) => messages::text("Working out the file size…").to_owned(),
            Estimate::Failed => messages::text("The file size could not be worked out.").to_owned(),
        }
    }
}

#[derive(Clone)]
pub(super) struct EstimateJob {
    id: u64,
    image: Image,
    encoding: Encoding,
}

/// The copy is made whole and only counted: nothing else says how small a picture gets.
pub(super) fn work_estimate(job: EstimateJob) -> Result<u64, Notice> {
    formats::encode_jpeg(&job.image, job.encoding).map(|file| file.len() as u64)
}

impl Dialog {
    fn export(shown: Shown, secondary: u32) -> Self {
        let mut quality = NumberField::whole(i64::from(JPEG_QUALITY), 1, 100);
        quality.set_format(quality.format().with_unit("%"));
        // Typing at once replaces it rather than adding digits to it.
        quality.field_mut().select_all();
        Self {
            panel: Panel::Export,
            fields: vec![quality],
            focus: 0,
            followed: 0,
            keep: false,
            export: Some(ExportDraft {
                see_through: shown.image.is_see_through(),
                shown,
                matte: Matte::White,
                secondary,
                estimate: Estimate::Working(None),
                asked: None,
            }),
        }
    }

    /// The quality typed, or nothing while it says none.
    pub fn quality(&self) -> Option<u8> {
        self.export.as_ref()?;
        self.number(0).map(|quality| quality.clamp(1, 100) as u8)
    }
}

impl App {
    /// The picture as it is seen: with a piece still floating laid where it floats, and whatever
    /// is being typed or clicked together as it is drawn so far.
    fn shown_picture(&mut self) -> Result<Shown, Notice> {
        // The side a polygon reaches towards the pointer is not drawn yet.
        self.redraw_polygon(None);
        Ok(Shown {
            image: crate::printing::shown_picture(self)?,
            source: self.shown_source(),
        })
    }

    fn shown_source(&self) -> Source {
        Source {
            context: self.document_context,
            revision: self.document.revision(),
        }
    }

    /// **Export as JPEG…**: end what the pointer is in the middle of, and open the panel.
    pub(super) fn begin_jpeg_export(&mut self) {
        if self.standing() || self.dialog.is_some() {
            return;
        }
        self.let_go();
        // The colour being picked is kept as it stands, as for any other command.
        self.close_picker();
        if self.after_picture_work(Command::ExportJpeg) {
            return;
        }
        if let Some(refusal) = formats::jpeg_refusal(self.image.width(), self.image.height()) {
            self.report_trouble(refusal);
            return;
        }
        match self.shown_picture() {
            Ok(shown) => {
                self.dialog = Some(Dialog::export(shown, self.secondary));
                self.estimate_export();
            }
            Err(trouble) => self.report_trouble(trouble),
        }
        self.repaint.whole();
    }

    /// Work out how large the file would be the way the panel stands now, unless that is what was
    /// asked for last. Half-typed digits that say no number change nothing.
    pub(super) fn estimate_export(&mut self) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        let Some((quality, draft)) = dialog.quality().zip(dialog.export.as_mut()) else {
            return;
        };
        let encoding = draft.encoding(quality);
        if draft.asked.is_some_and(|(_, asked)| asked == encoding) {
            return;
        }
        self.estimate_id = self.estimate_id.wrapping_add(1);
        draft.asked = Some((self.estimate_id, encoding));
        draft.estimate = Estimate::Working(match draft.estimate {
            Estimate::Known(bytes) => Some(bytes),
            Estimate::Working(known) => known,
            Estimate::Failed => None,
        });
        self.estimate_work.submit(EstimateJob {
            id: self.estimate_id,
            image: draft.shown.image.clone(),
            encoding,
        });
        self.repaint.whole();
        self.poll_estimate_work();
    }

    pub(super) fn poll_estimate_work(&mut self) {
        let draft = self.dialog.as_mut().and_then(|d| d.export.as_mut());
        let Some(draft) = draft else {
            // Nobody is asking any more: what waits is not worked out, and what is being worked
            // out is let go of as soon as it is done.
            self.estimate_work.discard_pending();
            while self.estimate_work.poll().is_some() {}
            return;
        };
        while let Some((job, size)) = self.estimate_work.poll() {
            if draft.asked.is_some_and(|(id, _)| id == job.id) {
                draft.estimate = size
                    .and_then(|size| size)
                    .map_or(Estimate::Failed, Estimate::Known);
                self.repaint.whole();
            }
        }
    }

    pub(super) fn choose_quality(&mut self, quality: u8) {
        if let Some(number) = self.size_mut(0) {
            number.set_value(f64::from(quality));
        }
        self.estimate_export();
    }

    pub(super) fn choose_matte(&mut self, matte: Matte) {
        let draft = self.dialog.as_mut().and_then(|d| d.export.as_mut());
        if let Some(draft) = draft {
            draft.matte = matte;
        }
        self.estimate_export();
    }

    /// The panel's own answer: File Explorer asks where the copy goes.
    pub(super) fn confirm_export(&mut self, mut dialog: Dialog) {
        // Digits that say no number give way to the last one that did.
        dialog.fields[0].commit();
        let quality = dialog.quality().unwrap_or(JPEG_QUALITY);
        let Some(draft) = dialog.export else {
            return;
        };
        let request = Request {
            encoding: draft.encoding(quality),
            shown: draft.shown,
        };
        let suggested = self
            .document
            .path()
            .map(|path| path.with_extension("jpg"))
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "picture.jpg".to_owned());
        let question = document::Asking::new(
            file_question::Purpose::Save,
            vec![files::Filter::named(
                messages::text("JPEG pictures"),
                ["jpg", "jpeg"],
            )],
        )
        .called(messages::text("Export JPEG"), messages::text("Export"))
        .suggesting(&suggested);
        let step = self
            .document
            .ask(FileChoice::JpegExport(Box::new(request)), question);
        self.carry_out(step);
    }

    /// Write the copy asked for to the file chosen for it.
    pub(super) fn export_jpeg(&mut self, request: Request, path: PathBuf) {
        let publication = self.document.publication_for(&path);
        self.write_copy(request, path, publication);
    }

    fn write_copy(&mut self, request: Request, path: PathBuf, publication: Publication) {
        // A window still waiting for a save to close stays open for this later request.
        self.document.cancel_pending_leave();
        self.jpeg_export.submit(
            request.shown.image,
            path,
            request.encoding,
            request.shown.source,
            publication,
        );
        self.repaint.whole();
    }

    /// Retry only the exact failed row and its still-current picture version.
    /// A changed/replaced picture needs a new deliberate Export action rather
    /// than silently sending different pixels to the earlier destination.
    pub fn can_retry_jpeg_export(&self, id: u64) -> bool {
        if self.picture_work_pending() || self.drag.is_some() || self.standing() {
            return false;
        }
        self.jpeg_export
            .failures()
            .any(|failure| failure.id == id && failure.source == self.shown_source())
    }

    pub fn retry_jpeg_export(&mut self, id: u64) -> bool {
        if !self.can_retry_jpeg_export(id) {
            return false;
        }
        let failure = self
            .jpeg_export
            .failures()
            .find(|failure| failure.id == id)
            .cloned()
            .expect("the failure just found");
        let shown = match self.shown_picture() {
            Ok(shown) => shown,
            Err(trouble) => {
                self.report_trouble(trouble);
                return false;
            }
        };
        let request = Request {
            shown,
            encoding: failure.encoding,
        };
        self.write_copy(request, failure.path, failure.publication);
        true
    }

    /// Export the picture as it is seen, as the panel and File Explorer would be answered.
    #[cfg(test)]
    pub(crate) fn export_for_test(&mut self, path: impl Into<PathBuf>, quality: u8) {
        self.begin_jpeg_export();
        let mut dialog = self.dialog.take().expect("the export panel");
        dialog.fields[0].set_value(f64::from(quality));
        let draft = dialog.export.expect("an export");
        let request = Request {
            encoding: draft.encoding(quality),
            shown: draft.shown,
        };
        self.export_jpeg(request, path.into());
    }
}

#[cfg(test)]
#[path = "export_dialog_tests.rs"]
mod tests;
