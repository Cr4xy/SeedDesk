//! Transcript shaping adapter built on `seeddesk_mutator_paint::shaping`.
//! Adds the transcript-specific `MessageRequest` job onto the shared bounded
//! paragraph worker without creating a reverse dependency into `ui::transcript`.

pub(crate) use seeddesk_mutator_paint::shaping::*;

use crate::ui::paint::Font;
use std::sync::Arc;

pub(crate) struct MessageRequest {
    pub source: Arc<String>,
    pub layout: Option<super::super::cache::markdown::MarkdownMessageLayout>,
    pub room: crate::markdown::Room,
    pub size: f32,
    pub font: Font,
    /// Whether the message is laid out as outside text, as a Quarantine
    /// chat's are. The worker's thread lays it out, so the request carries it.
    pub outside: bool,
}

impl MessageRequest {
    fn bytes(&self) -> usize {
        self.source.capacity()
            + self.layout.as_ref().map_or(0, |layout| {
                super::super::cache::markdown::cached_markdown_message_bytes(0, layout)
            })
    }
}

pub(crate) type MessageTicket = CustomTicket<Arc<super::super::cache::active::Payload>>;

pub(crate) fn submit_message(
    views: &Views,
    request: MessageRequest,
) -> Result<MessageTicket, Box<MessageRequest>> {
    let bytes = request.bytes();
    views.submit_custom(request, bytes, |request, cancelled, report| {
        let payload = super::super::cache::active::prepare(request, cancelled, report)?;
        let bytes = payload.bytes;
        Ok((payload, bytes))
    })
}
