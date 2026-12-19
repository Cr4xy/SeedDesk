//! AT-SPI bridge sharing one control schema across apps, shell, and Mutator; joins the bus only
//! when screen-reader access is requested, strips secret values even if supplied, never recycles
//! object paths, and reconfirms targets in the UI loop.
//! See `docs/agents/reference/ACCESSIBILITY.md` for the full bridge design.

pub mod dwell;
mod engine;
pub mod geometry;
mod introspection;
pub use seeddesk_ui_contract::pointer;
pub mod service;
mod serving;
mod text;
mod wire;

pub use engine::{
    reference, Action, Bridge, Interaction, Range, Rectangle, Region, Reply, Source, Span, Target,
    Text, TextSelection, WindowSnapshot, ACCESSIBLE, CACHE, MAX_NODES, ROOT, STATE_ACTIVE,
    STATE_CHECKABLE, STATE_CHECKED, STATE_DEFUNCT, STATE_EDITABLE, STATE_ENABLED, STATE_EXPANDABLE,
    STATE_EXPANDED, STATE_FOCUSABLE, STATE_FOCUSED, STATE_SELECTABLE, STATE_SELECTED,
    STATE_SENSITIVE, STATE_SHOWING, STATE_VISIBLE,
};
pub use serving::{
    serve_on, socket_of, Bus, Discovery, Following, QueryRequest, Request, RetryWait, Session,
    Transport, Wake,
};
pub use text::{
    CharacterSelection, TextAnswer, TextChange, TextError, TextQuery, TextQueryKind, TextRectangle,
    TextState, TextUpdate,
};
pub use wire::{
    Message, Value, FLAG_NO_REPLY_EXPECTED, MESSAGE_TYPE_ERROR, MESSAGE_TYPE_METHOD_CALL,
    MESSAGE_TYPE_METHOD_RETURN, MESSAGE_TYPE_SIGNAL,
};

#[cfg(test)]
mod tests;
