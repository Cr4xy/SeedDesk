//! Thread-local painted caret and editor-row geometry recorded during paint
//! passes so IME preedit overlays align cleanly with painted text rows.

use crate::paint::{Area, Color};
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
};

#[derive(Clone)]
pub struct RowPaint {
    pub source_ptr: usize,
    pub editor_id: usize,
    pub source: std::ops::Range<usize>,
    pub area: Area,
    pub left: i32,
    pub baseline: i32,
    pub size: f32,
    pub color: Color,
    pub wrapped: bool,
    pub line_height: i32,
    pub layout: Option<Arc<seeddesk_ui::text_layout::LineLayout>>,
}

thread_local! {
    static PAINTED_CARET: Cell<Option<Area>> = const { Cell::new(None) };
    static PAINTED_ROWS: RefCell<Vec<RowPaint>> = const { RefCell::new(Vec::new()) };
}

pub fn record_caret(area: Area) {
    PAINTED_CARET.with(|p| p.set(Some(area)));
}

pub fn record_row(row: RowPaint) {
    PAINTED_ROWS.with(|rows| {
        if rows.borrow().len() < 512 {
            rows.borrow_mut().push(row);
        }
    });
}

pub fn begin_carets() {
    PAINTED_CARET.with(|p| p.set(None));
    PAINTED_ROWS.with(|r| r.borrow_mut().clear());
}

pub fn painted_caret() -> Option<Area> {
    PAINTED_CARET.with(Cell::get)
}

pub fn with_painted_rows<R>(f: impl FnOnce(&[RowPaint]) -> R) -> R {
    PAINTED_ROWS.with(|rows| f(&rows.borrow()))
}

pub fn with_painted_rows_mut<R>(f: impl FnOnce(&mut Vec<RowPaint>) -> R) -> R {
    PAINTED_ROWS.with(|rows| f(&mut rows.borrow_mut()))
}
