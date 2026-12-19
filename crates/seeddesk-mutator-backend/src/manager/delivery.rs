use crate::ChatStatus;

/// Before a conversation starts, non-empty Enter appends to the prepared opening without sending,
/// and an empty Enter sends all prepared messages together; once started, Enter sends immediately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnterStep {
    Prepare,
    /// Send everything this chat has prepared, in the order it was written:
    /// the empty Enter that starts a conversation, whether the messages were
    /// written a moment ago or before the machine was last turned off.
    Start,
    Send,
}

/// Empty Enter with prepared messages starts the conversation because it otherwise does nothing,
/// ensuring no written text is sent on the same Enter. `begun` flips as soon as the opening leaves
/// (seconds before the agent receives it), so messages typed in between go as follow-ups rather
/// than mutating the spent opening.
pub fn message_enter_step(begun: bool, prepared: usize, text: &str) -> EnterStep {
    if begun {
        EnterStep::Send
    } else if text.is_empty() && prepared > 0 {
        EnterStep::Start
    } else {
        EnterStep::Prepare
    }
}

/// Disposition of a user message: nothing typed into a live chat is ever dropped or held longer
/// than the backend requires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageDisposition {
    Submit,
    /// The agent is answering, and its backend can take a message into the
    /// turn it is running: the message redirects work already under way.
    Steer,
    /// Agent is mid-handshake or has not yet named its started turn, so the message waits until
    /// deliverable; every `Hold` state resolves on its own.
    Hold,
    /// Reached only in mixed chats when the active model stopped before the message could join its
    /// turn; the message stays in the conversation for the next handover.
    Recorded,
    /// The agent process is gone. Nothing can carry the message, and the chat
    /// must be taken up again before it can.
    Refuse,
}

/// Backend turn_active, not displayed status, decides if a turn is running (quiet/stalled turns
/// still accept steer).
pub fn message_disposition(
    status: &ChatStatus,
    turn_active: bool,
    can_steer: bool,
) -> MessageDisposition {
    if matches!(status, ChatStatus::Failed(_)) {
        return MessageDisposition::Refuse;
    }
    if turn_active {
        if can_steer {
            MessageDisposition::Steer
        } else {
            MessageDisposition::Hold
        }
    } else if matches!(status, ChatStatus::Ready) {
        MessageDisposition::Submit
    } else {
        MessageDisposition::Hold
    }
}
