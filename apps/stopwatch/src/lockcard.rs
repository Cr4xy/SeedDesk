//! The public clocks displayed while the account is locked. Exact moments
//! let the desktop keep counting without asking this process for each digit.
use crate::{
    lock_card::{Content, Document, Row, Value, SCHEMA},
    model::{Countdown, Session},
};

pub fn document(session: &Session) -> Document {
    let mut rows = Vec::new();
    if let Some(since_ms) = session.stopwatch.since {
        rows.push(Row {
            label: crate::locale::text("Stopwatch").into(),
            value: Value::Elapsed {
                since_ms,
                accumulated_ms: session.stopwatch.counted,
            },
        });
    }
    let mut timers: Vec<_> = session
        .countdowns
        .iter()
        .filter(|timer| timer.countdown.is_running() || timer.countdown.is_ringing())
        .collect();
    timers.sort_by_key(|timer| match timer.countdown {
        Countdown::Ringing(ran) => (0, ran.at),
        Countdown::Running(deadline) => (1, deadline.ends),
        _ => (2, 0),
    });
    let available = crate::lock_card::MAX_ROWS.saturating_sub(rows.len());
    let visible = if timers.len() > available {
        available.saturating_sub(1)
    } else {
        timers.len()
    };
    for timer in timers.iter().take(visible) {
        let value = match timer.countdown {
            Countdown::Running(deadline) => Value::Countdown {
                ends_at_ms: deadline.ends,
                finished: crate::locale::text("Finished").into(),
            },
            Countdown::Ringing(_) => Value::Text {
                text: crate::locale::text("Finished").into(),
            },
            Countdown::Idle | Countdown::Held(_) => continue,
        };
        rows.push(Row {
            label: seeddesk_app_documents::markup::shortened(
                &crate::lock_card::displayable(timer.label()),
                crate::lock_card::MAX_TEXT_CHARS - 1,
            ),
            value,
        });
    }
    if timers.len() > visible {
        rows.push(Row {
            label: crate::locale::message(
                "{count} more countdowns",
                &[("count", &(timers.len() - visible).to_string())],
            ),
            value: Value::Text {
                text: crate::locale::text("Open Stopwatch to see them").into(),
            },
        });
    }
    Document {
        schema: SCHEMA,
        title: crate::locale::text("Stopwatch").into(),
        expires_at_ms: None,
        content: Content::Status { rows },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn running_clocks_are_live_and_clear_when_stopped() {
        let mut session = Session::default();
        session.stopwatch.counted = 5000;
        session.stopwatch.start(1000);
        session.countdowns[0].countdown = Countdown::started(10000, 1000);
        let card = document(&session);
        assert!(card.valid("stopwatch"));
        let Content::Status { rows } = card.content else {
            panic!("status")
        };
        assert_eq!(rows[0].value.reading(3000), "00:00:07");
        assert_eq!(rows[1].value.reading(3000), "00:00:08");
        assert_eq!(rows[1].value.reading(11000), "Finished");
        session.stopwatch.since = None;
        session.countdowns[0].countdown = Countdown::Idle;
        assert!(matches!(document(&session).content, Content::Status { rows } if rows.is_empty()));
    }
    #[test]
    fn urgent_clocks_and_a_remainder_keep_the_card_valid() {
        let mut session = Session::default();
        for index in 1..50 {
            session.add().unwrap();
            session.countdowns[index].name = "🕰".repeat(300);
        }
        for (index, timer) in session.countdowns.iter_mut().enumerate() {
            timer.countdown = Countdown::started(index as u64 * 1000 + 1, 0);
        }
        session.settle(2000);
        let card = document(&session);
        assert!(card.valid("stopwatch"));
        let Content::Status { rows } = card.content else {
            panic!("status")
        };
        assert_eq!(rows.len(), crate::lock_card::MAX_ROWS);
        assert_eq!(
            rows[0].value,
            Value::Text {
                text: "Finished".into()
            }
        );
        assert!(rows.last().unwrap().label.ends_with("more countdowns"));
    }
    #[test]
    fn a_name_with_direction_marks_keeps_the_card_valid_and_shows_the_rest() {
        let mut session = Session::default();
        session.countdowns[0].name = "Tea \u{2067}brew\u{2069} \u{202e}now".into();
        session.countdowns[0].countdown = Countdown::started(10_000, 1000);
        let card = document(&session);
        assert!(card.valid("stopwatch"));
        let Content::Status { rows } = card.content else {
            panic!("status")
        };
        assert_eq!(rows[0].label, "Tea brew now");
    }
}
