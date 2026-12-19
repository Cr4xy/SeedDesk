//! Timed parks over real hosts, the real sandbox and typed MCP portal. Time
//! moves only on the session's manual clock; no model polls the wait.

use super::hosted::{
    await_message_taken, chat_after_a_first_turn, descendants_of, projection, select,
};
use super::*;
use crate::frontend::headless::{hosted::set_session, HeadlessMutator};
use crate::restart_wait::DurableRestartWait;

const RESUMED: &str = "Mutator resumed this conversation from its timed wait.";
const REASON: &str = "Measure the Test Job timings from the gates that ran meanwhile";
const STEP: Duration = Duration::from_millis(500);
/// The clock step while waiting on a timed park's setup or recovery:
/// small enough that provider fencing and host recovery can progress
/// without racing the session clock toward the wait's deadline.
const FINE_STEP: Duration = Duration::from_millis(10);

struct TimedChat {
    headless: HeadlessMutator,
    identity: String,
}

impl TimedChat {
    fn open() -> Self {
        set_session("timed-park-before");
        let (temporary, repository) = test_repository_with_providers();
        let mut headless =
            HeadlessMutator::open_hosted_with(temporary, repository, &[Backend::Codex]);
        headless.report_idle_merge_manager();
        let (_, identity) = chat_after_a_first_turn(&mut headless);
        Self { headless, identity }
    }

    fn say(&mut self, text: &str) {
        let index = self
            .headless
            .mutator
            .chats
            .iter()
            .position(|entry| entry.identity() == self.identity)
            .unwrap();
        if self.headless.mutator.active_chat != Some(index) {
            select(&mut self.headless, &self.identity);
        }
        self.headless.focus();
        self.headless.type_text(text);
        self.headless.press_key(Keysym::Return, None);
        await_message_taken(&mut self.headless, &self.identity, text);
    }

    fn answer_path(&self) -> PathBuf {
        crate::frontend::headless::hosted::ProviderDoubles::input_log(
            &self.headless.hosted().home,
            Backend::Codex,
        )
        .with_file_name(format!(
            "seeddesk-mutator-tool-{}",
            crate::timed_park::TOOL_NAME
        ))
    }

    fn ask(&mut self, minutes: u64) {
        let _ = fs::remove_file(self.answer_path());
        self.say(&format!(
            "CallTool {} {}",
            crate::timed_park::TOOL_NAME,
            serde_json::json!({"minutes": minutes, "reason": REASON})
        ));
    }

    fn answer(&mut self) -> String {
        let path = self.answer_path();
        self.headless.run_until("the immediate answer", |_| {
            fs::read_to_string(&path)
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .is_some()
        });
        let result: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        assert!(result.get("probe_error").is_none(), "{result}");
        result.to_string()
    }

    fn wait(&self) -> Option<DurableRestartWait> {
        self.headless
            .mutator
            .chat_store
            .read_restart_wait(&self.identity)
            .unwrap()
    }

    fn timer(&self) -> crate::timed_park::Timer {
        self.wait().unwrap().timer.unwrap()
    }

    fn await_parked(&mut self) {
        let identity = self.identity.clone();
        self.headless.run_until_time_passes(
            "the timed park to show in the chat",
            FINE_STEP,
            |headless| {
                headless
                    .mutator
                    .chat_store
                    .read_restart_wait(&identity)
                    .unwrap()
                    .is_some_and(|wait| wait.timer.is_some() && wait.woke.is_none())
                    && headless
                        .hosted()
                        .host_pid(&identity)
                        .is_some_and(|host| descendants_of(host).is_empty())
                    && headless.mutator.chats.iter().any(|entry| {
                        let status = entry.status_line(now_unix_ms()).0;
                        entry.identity() == identity
                            && entry.shared.provider_parked
                            && entry
                                .shared
                                .restart_wait
                                .as_ref()
                                .is_some_and(|wait| wait.timer.is_some())
                            && entry.agent_is_running()
                            && status.starts_with("Parked until ")
                            && status.ends_with(&format!(": {REASON}"))
                    })
                    && projection(headless, &identity).iter().any(|(_, text)| {
                        text.contains("It resumes on its own then.") && text.contains(REASON)
                    })
            },
        );
    }

    fn restart(mut self, session: &str) -> Self {
        self.headless = self.headless.restart_hosted(session);
        self.headless.report_idle_merge_manager();
        self
    }

    fn resumed(&self) -> usize {
        self.headless
            .hosted()
            .provider_input_log()
            .matches(RESUMED)
            .count()
    }

    fn await_resumed(&mut self) -> String {
        let identity = self.identity.clone();
        self.headless.run_until_time_passes(
            "the single continuation and its turn to finish",
            STEP,
            |headless| {
                headless
                    .hosted()
                    .provider_input_log()
                    .matches(RESUMED)
                    .count()
                    == 1
                    && headless
                        .mutator
                        .chat_store
                        .read_restart_wait(&identity)
                        .unwrap()
                        .is_none()
                    && headless
                        .mutator
                        .chat_store
                        .read_chat_queued(&identity)
                        .unwrap()
                        .is_empty()
                    && headless
                        .mutator
                        .chats
                        .iter()
                        .any(|entry| entry.identity() == identity && !entry.agent_is_running())
            },
        );
        let log = self.headless.hosted().provider_input_log();
        log.split(RESUMED).nth(1).unwrap().to_owned()
    }
}

#[test]
fn a_timed_park_survives_a_restart_and_resumes_once_at_its_deadline_and_not_before() {
    seeddesk_test_seal::seal_test!();
    let mut chat = TimedChat::open();
    chat.ask(60);
    let answer = chat.answer();
    assert!(answer.contains("Parked for 1 hour until"), "{answer}");
    chat.await_parked();
    let timer = chat.timer();
    assert_eq!(timer.minutes, 60);
    assert_eq!(timer.reason, REASON);
    assert_eq!(
        timer.deadline_unix_ms - timer.started_unix_ms,
        60 * 60 * 1000
    );
    let id = chat.wait().unwrap().id;
    // Advance to 10 min before the recorded deadline rather than a fixed offset so clock steps
    // during parking cannot push the restart past it.
    let ten_minutes_before = timer.deadline_unix_ms - 10 * 60 * 1000;
    let now = seeddesk_core::clock::wall_unix_millis();
    assert!(
        now < ten_minutes_before,
        "parking consumed more than fifty minutes of the one-hour wait: now={now} deadline={}",
        timer.deadline_unix_ms
    );
    chat.headless
        .advance(Duration::from_millis(ten_minutes_before - now));
    chat = chat.restart("timed-park-before");
    chat.await_parked();
    assert_eq!(chat.resumed(), 0);
    assert_eq!(chat.wait().unwrap().id, id);
    let now = seeddesk_core::clock::wall_unix_millis();
    assert!(now < timer.deadline_unix_ms);
    chat.headless
        .advance(Duration::from_millis(timer.deadline_unix_ms - now));
    let wake = chat.await_resumed();
    assert!(wake.contains("The time you parked for is up."), "{wake}");
    assert!(wake.contains("Requested: 1 hour (until "), "{wake}");
    assert!(
        wake.contains(&format!("Reason you gave: {REASON}")),
        "{wake}"
    );
    assert!(
        wake.contains(&format!(
            "The wait started at {} and ended at ",
            crate::manager::send_time_label(timer.started_unix_ms)
        )),
        "{wake}"
    );
    assert!(
        wake.contains(&crate::manager::send_time_label(timer.deadline_unix_ms)),
        "{wake}"
    );
    chat.headless.advance(Duration::from_secs(60 * 60));
    chat = chat.restart("timed-park-later");
    let identity = chat.identity.clone();
    chat.headless
        .run_until_time_passes("the restored chat to be idle", STEP, |headless| {
            headless
                .mutator
                .chats
                .iter()
                .any(|entry| entry.identity() == identity && !entry.agent_is_running())
        });
    assert_eq!(chat.resumed(), 1);
}

#[test]
fn a_timed_park_ends_early_when_the_person_writes() {
    seeddesk_test_seal::seal_test!();
    let mut chat = TimedChat::open();
    chat.ask(24 * 60);
    chat.await_parked();
    chat.say("Measure what is there now");
    let wake = chat.await_resumed();
    assert!(
        wake.contains("The person sent new input, which ended the wait early."),
        "{wake}"
    );
    assert!(wake.contains("Requested: 24 hours"), "{wake}");
    assert!(
        wake.contains(&format!("Reason you gave: {REASON}")),
        "{wake}"
    );
    assert!(wake.contains("Measure what is there now"), "{wake}");
}
