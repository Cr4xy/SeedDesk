//! Models are downloaded and smoke-opened once at startup, then closed so an idle helper holds no
//! model in memory.
//! Each dictation opens the model while the person speaks and closes it after writing; the mic is
//! open only between listen and stop or cancel.

use crate::protocol::{Event, ModelChoice, ModelProblem, ModelState, Report, SessionProblem};

/// Below this level everything heard is silence: the model is not asked,
/// because it is known to invent words for silence.
const SILENCE: f32 = 0.003;

/// Turns 16 kHz mono speech into text.
pub trait Recogniser {
    /// `language` is a model language code, or `auto`.
    fn transcribe(&mut self, samples: &[f32], language: &str) -> Result<String, String>;
}

pub trait Models {
    fn prepare(
        &mut self,
        choice: ModelChoice,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), ModelProblem>;
    fn open(&mut self, choice: ModelChoice) -> Result<Box<dyn Recogniser>, ModelProblem>;
    /// Forget a model that could not be opened, so it is downloaded again.
    fn forget(&mut self, choice: ModelChoice);
}

pub struct Recorded {
    /// The 16 kHz mono samples heard.
    pub samples: Vec<f32>,
    pub limit_reached: bool,
}

pub trait Microphone {
    fn record(&mut self, session: u64) -> Box<dyn Recording>;
}

pub trait Recording {
    /// The 16 kHz mono samples heard and whether the duration limit was
    /// reached, or `None` when no microphone could be recorded.
    fn finish(self: Box<Self>) -> Option<Recorded>;
}

struct Listening {
    session: u64,
    language: String,
    recording: Box<dyn Recording>,
}

pub struct Pipeline {
    microphone: Box<dyn Microphone>,
    models: Box<dyn Models>,
    choice: Option<ModelChoice>,
    ready: bool,
    listening: Option<Listening>,
    recogniser: Option<Box<dyn Recogniser>>,
}

impl Pipeline {
    pub fn new(microphone: Box<dyn Microphone>, models: Box<dyn Models>) -> Self {
        Self {
            microphone,
            models,
            choice: None,
            ready: false,
            listening: None,
            recogniser: None,
        }
    }

    pub fn handle(&mut self, event: Event, report: &mut dyn FnMut(Report)) {
        match event {
            // Rejoining a restored watch for the same model across a desktop
            // generation reload must not discard an active recording, drop an
            // opened recogniser, or re-prepare an already ready model.
            Event::Run { model }
                if self.choice == Some(model) && (self.listening.is_some() || self.ready) => {}
            Event::Run { model } | Event::Model { model } => {
                self.drop_listening();
                self.recogniser = None;
                self.choice = Some(model);
                self.ready = false;
                self.prepare(model, report);
            }
            Event::Listen { session, language } => {
                self.drop_listening();
                let recording = self.microphone.record(session);
                self.listening = Some(Listening {
                    session,
                    language,
                    recording,
                });
                // Opened while the person speaks, so it is ready when they stop.
                if let Some(choice) = self.choice.filter(|_| self.ready) {
                    match self.models.open(choice) {
                        Ok(recogniser) => self.recogniser = Some(recogniser),
                        Err(problem) => self.unreadable(choice, problem, report),
                    }
                }
            }
            Event::Stop { session } => {
                self.finish_listening(session, false, report);
            }
            Event::Cancel { session } => {
                if self
                    .listening
                    .as_ref()
                    .is_some_and(|listening| listening.session == session)
                {
                    self.drop_listening();
                    self.recogniser = None;
                }
            }
            // The watch's reader ends the process for this one.
            Event::Quit { .. } => {}
        }
    }

    /// The active recording for `session` hit the two-minute capture ceiling
    /// and closed on its own: tell the desktop immediately, then transcribe
    /// and answer with what was captured.
    pub fn limit_reached(&mut self, session: u64, report: &mut dyn FnMut(Report)) {
        self.finish_listening(session, true, report);
    }

    fn finish_listening(
        &mut self,
        session: u64,
        reached_limit: bool,
        report: &mut dyn FnMut(Report),
    ) {
        let Some(listening) = self.listening.take() else {
            return;
        };
        if listening.session != session {
            self.listening = Some(listening);
            return;
        }
        let heard = listening.recording.finish();
        let capped = heard
            .as_ref()
            .is_some_and(|recorded| recorded.limit_reached || reached_limit);
        if capped {
            report(Report::limit_reached(session));
        }
        let answer = match heard {
            None => Report::failed(session, SessionProblem::Microphone),
            Some(recorded) if loudest(&recorded.samples) < SILENCE => {
                Report::heard(session, String::new())
            }
            Some(recorded) => match self.recogniser.as_mut() {
                None => Report::failed(session, SessionProblem::Recognition),
                Some(recogniser) => {
                    match recogniser.transcribe(&recorded.samples, &listening.language) {
                        Ok(text) => Report::heard(session, text),
                        Err(error) => {
                            eprintln!("dictation: recognition failed: {error}");
                            Report::failed(session, SessionProblem::Recognition)
                        }
                    }
                }
            },
        };
        self.recogniser = None;
        report(answer);
    }

    fn prepare(&mut self, choice: ModelChoice, report: &mut dyn FnMut(Report)) {
        // Progress is said at most once per percent, not once per piece.
        let mut said = None;
        let prepared = self.models.prepare(choice, &mut |done, total| {
            let percent = done.saturating_mul(100) / total.max(1);
            if said != Some(percent) {
                said = Some(percent);
                report(Report::model(ModelState::Downloading { done, total }));
            }
        });
        let checked = prepared.and_then(|()| self.models.open(choice).map(drop));
        match checked {
            Ok(()) => {
                self.ready = true;
                report(Report::model(ModelState::Ready));
            }
            Err(ModelProblem::Unreadable) => {
                self.unreadable(choice, ModelProblem::Unreadable, report);
            }
            Err(problem) => report(Report::model(ModelState::Failed { problem })),
        }
    }

    fn unreadable(
        &mut self,
        choice: ModelChoice,
        problem: ModelProblem,
        report: &mut dyn FnMut(Report),
    ) {
        self.ready = false;
        self.models.forget(choice);
        report(Report::model(ModelState::Failed { problem }));
    }

    fn drop_listening(&mut self) {
        if let Some(listening) = self.listening.take() {
            drop(listening.recording.finish());
        }
    }
}

fn loudest(samples: &[f32]) -> f32 {
    samples
        .iter()
        .fold(0f32, |loudest, sample| loudest.max(sample.abs()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    type Log = Rc<RefCell<Vec<String>>>;

    struct FakeMicrophone {
        log: Log,
        /// What each recording hears, in turn; `None` is no microphone.
        heard: Vec<Option<Recorded>>,
    }

    struct FakeRecording {
        log: Log,
        heard: Option<Recorded>,
    }

    impl Microphone for FakeMicrophone {
        fn record(&mut self, _session: u64) -> Box<dyn Recording> {
            self.log.borrow_mut().push("microphone open".into());
            Box::new(FakeRecording {
                log: self.log.clone(),
                heard: self.heard.remove(0),
            })
        }
    }

    impl Recording for FakeRecording {
        fn finish(self: Box<Self>) -> Option<Recorded> {
            self.log.borrow_mut().push("microphone closed".into());
            self.heard
        }
    }

    struct FakeRecogniser {
        log: Log,
    }

    impl Recogniser for FakeRecogniser {
        fn transcribe(&mut self, samples: &[f32], language: &str) -> Result<String, String> {
            self.log.borrow_mut().push(format!(
                "transcribe {} samples in {language}",
                samples.len()
            ));
            Ok(format!(" Heard {} samples.", samples.len()))
        }
    }

    struct FakeModels {
        log: Log,
        download: Result<(), ModelProblem>,
        opens: bool,
    }

    impl Models for FakeModels {
        fn prepare(
            &mut self,
            choice: ModelChoice,
            progress: &mut dyn FnMut(u64, u64),
        ) -> Result<(), ModelProblem> {
            self.log.borrow_mut().push(format!("prepare {choice:?}"));
            for done in [0, 10, 11, 50, 100] {
                progress(done, 100);
            }
            self.download
        }
        fn open(&mut self, choice: ModelChoice) -> Result<Box<dyn Recogniser>, ModelProblem> {
            self.log.borrow_mut().push(format!("open {choice:?}"));
            if self.opens {
                Ok(Box::new(FakeRecogniser {
                    log: self.log.clone(),
                }))
            } else {
                Err(ModelProblem::Unreadable)
            }
        }
        fn forget(&mut self, choice: ModelChoice) {
            self.log.borrow_mut().push(format!("forget {choice:?}"));
        }
    }

    fn recorded(samples: Vec<f32>) -> Option<Recorded> {
        Some(Recorded {
            samples,
            limit_reached: false,
        })
    }

    fn capped(samples: Vec<f32>) -> Option<Recorded> {
        Some(Recorded {
            samples,
            limit_reached: true,
        })
    }

    fn fixture(
        heard: Vec<Option<Recorded>>,
        download: Result<(), ModelProblem>,
        opens: bool,
    ) -> (Pipeline, Log) {
        let log = Log::default();
        let pipeline = Pipeline::new(
            Box::new(FakeMicrophone {
                log: log.clone(),
                heard,
            }),
            Box::new(FakeModels {
                log: log.clone(),
                download,
                opens,
            }),
        );
        (pipeline, log)
    }

    fn run(pipeline: &mut Pipeline, events: Vec<Event>) -> Vec<Report> {
        let mut reports = Vec::new();
        for event in events {
            pipeline.handle(event, &mut |report| reports.push(report));
        }
        reports
    }

    fn speech(samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|at| (at as f32 * 0.05).sin() * 0.2)
            .collect()
    }

    #[test]
    fn the_model_is_made_ready_then_a_dictation_is_heard_and_answered() {
        let (mut pipeline, log) = fixture(vec![recorded(speech(16_000))], Ok(()), true);
        let reports = run(
            &mut pipeline,
            vec![
                Event::Run {
                    model: ModelChoice::Balanced,
                },
                Event::Listen {
                    session: 1,
                    language: "de".into(),
                },
                Event::Stop { session: 1 },
            ],
        );
        assert_eq!(
            reports,
            [
                Report::model(ModelState::Downloading {
                    done: 0,
                    total: 100
                }),
                Report::model(ModelState::Downloading {
                    done: 10,
                    total: 100
                }),
                Report::model(ModelState::Downloading {
                    done: 11,
                    total: 100
                }),
                Report::model(ModelState::Downloading {
                    done: 50,
                    total: 100
                }),
                Report::model(ModelState::Downloading {
                    done: 100,
                    total: 100
                }),
                Report::model(ModelState::Ready),
                Report::heard(1, " Heard 16000 samples.".into()),
            ]
        );
        assert_eq!(
            *log.borrow(),
            [
                "prepare Balanced",
                "open Balanced",
                "microphone open",
                "open Balanced",
                "microphone closed",
                "transcribe 16000 samples in de",
            ]
        );
    }

    #[test]
    fn silence_is_answered_with_nothing_and_never_reaches_the_model() {
        let (mut pipeline, log) = fixture(vec![recorded(vec![0.001; 32_000])], Ok(()), true);
        let reports = run(
            &mut pipeline,
            vec![
                Event::Run {
                    model: ModelChoice::Fast,
                },
                Event::Listen {
                    session: 4,
                    language: "auto".into(),
                },
                Event::Stop { session: 4 },
            ],
        );
        assert_eq!(reports.last(), Some(&Report::heard(4, String::new())));
        assert!(!log
            .borrow()
            .iter()
            .any(|line| line.starts_with("transcribe")));
    }

    #[test]
    fn no_microphone_is_said_and_a_cancelled_dictation_says_nothing() {
        let (mut pipeline, log) = fixture(vec![None, recorded(speech(8_000))], Ok(()), true);
        let reports = run(
            &mut pipeline,
            vec![
                Event::Run {
                    model: ModelChoice::Fast,
                },
                Event::Listen {
                    session: 1,
                    language: "en".into(),
                },
                Event::Stop { session: 1 },
                Event::Listen {
                    session: 2,
                    language: "en".into(),
                },
                Event::Stop { session: 9 },
                Event::Cancel { session: 2 },
                Event::Stop { session: 2 },
            ],
        );
        assert_eq!(
            reports.last(),
            Some(&Report::failed(1, SessionProblem::Microphone))
        );
        assert_eq!(
            log.borrow()
                .iter()
                .filter(|line| *line == "microphone closed")
                .count(),
            2,
            "the cancelled microphone is closed too"
        );
        assert!(!log
            .borrow()
            .iter()
            .any(|line| line.starts_with("transcribe")));
    }

    #[test]
    fn a_failed_download_is_said_and_a_model_that_will_not_open_is_forgotten() {
        let (mut pipeline, _) = fixture(vec![], Err(ModelProblem::Network), true);
        let reports = run(
            &mut pipeline,
            vec![Event::Run {
                model: ModelChoice::Accurate,
            }],
        );
        assert_eq!(
            reports.last(),
            Some(&Report::model(ModelState::Failed {
                problem: ModelProblem::Network
            }))
        );

        let (mut pipeline, log) = fixture(vec![recorded(speech(16_000))], Ok(()), false);
        let reports = run(
            &mut pipeline,
            vec![
                Event::Run {
                    model: ModelChoice::Balanced,
                },
                Event::Listen {
                    session: 1,
                    language: "en".into(),
                },
                Event::Stop { session: 1 },
            ],
        );
        assert_eq!(
            reports[reports.len() - 2],
            Report::model(ModelState::Failed {
                problem: ModelProblem::Unreadable
            })
        );
        assert_eq!(
            reports.last(),
            Some(&Report::failed(1, SessionProblem::Recognition))
        );
        assert!(log.borrow().contains(&"forget Balanced".to_owned()));
    }

    #[test]
    fn restored_watch_run_for_same_model_preserves_active_listening_and_ready_state() {
        let (mut pipeline, log) = fixture(
            vec![recorded(speech(16_000)), recorded(speech(8_000))],
            Ok(()),
            true,
        );
        let setup = run(
            &mut pipeline,
            vec![
                Event::Run {
                    model: ModelChoice::Balanced,
                },
                Event::Listen {
                    session: 1,
                    language: "de".into(),
                },
            ],
        );
        assert_eq!(setup.last(), Some(&Report::model(ModelState::Ready)));

        // Desktop generation reload replays `run` for the active model while
        // the person is still speaking: keep the recording and recogniser.
        let rejoined = run(
            &mut pipeline,
            vec![Event::Run {
                model: ModelChoice::Balanced,
            }],
        );
        assert!(rejoined.is_empty(), "watch rejoin emits no spurious report");

        let finished = run(&mut pipeline, vec![Event::Stop { session: 1 }]);
        assert_eq!(finished, [Report::heard(1, " Heard 16000 samples.".into())]);

        // A same-model `run` arriving right after `stop` while ready is also
        // idempotent and does not re-open the model.
        let after_stop = run(
            &mut pipeline,
            vec![Event::Run {
                model: ModelChoice::Balanced,
            }],
        );
        assert!(after_stop.is_empty());
        assert_eq!(
            *log.borrow(),
            [
                "prepare Balanced",
                "open Balanced",
                "microphone open",
                "open Balanced",
                "microphone closed",
                "transcribe 16000 samples in de",
            ]
        );

        // Explicit `model` (e.g. Retry) still prepares again, and a different
        // model in `run` resets any active listening session.
        let retried = run(
            &mut pipeline,
            vec![Event::Model {
                model: ModelChoice::Balanced,
            }],
        );
        assert_eq!(retried.last(), Some(&Report::model(ModelState::Ready)));

        let switched = run(
            &mut pipeline,
            vec![
                Event::Listen {
                    session: 2,
                    language: "en".into(),
                },
                Event::Run {
                    model: ModelChoice::Fast,
                },
            ],
        );
        assert_eq!(switched.last(), Some(&Report::model(ModelState::Ready)));
        assert_eq!(
            log.borrow()
                .iter()
                .filter(|line| *line == "microphone closed")
                .count(),
            2
        );
    }

    #[test]
    fn restored_watch_run_for_same_model_after_open_failure_still_answers_stop() {
        let (mut pipeline, _) = fixture(vec![recorded(speech(16_000))], Ok(()), false);
        let _ = run(
            &mut pipeline,
            vec![
                Event::Run {
                    model: ModelChoice::Balanced,
                },
                Event::Listen {
                    session: 1,
                    language: "en".into(),
                },
                Event::Run {
                    model: ModelChoice::Balanced,
                },
            ],
        );
        let reports = run(&mut pipeline, vec![Event::Stop { session: 1 }]);
        assert_eq!(
            reports,
            [Report::failed(1, SessionProblem::Recognition)],
            "stop still answers the session instead of leaving the desktop writing"
        );
    }

    #[test]
    fn reaching_the_recording_limit_finishes_capture_and_transcribes_once() {
        let (mut pipeline, log) = fixture(
            vec![
                capped(speech(16_000)),
                capped(speech(12_000)),
                capped(vec![0.001; 8_000]),
            ],
            Ok(()),
            true,
        );
        let _ = run(
            &mut pipeline,
            vec![
                Event::Run {
                    model: ModelChoice::Balanced,
                },
                Event::Listen {
                    session: 1,
                    language: "en".into(),
                },
            ],
        );

        let mut reports = Vec::new();
        pipeline.limit_reached(1, &mut |report| reports.push(report));
        assert_eq!(
            reports,
            [
                Report::limit_reached(1),
                Report::heard(1, " Heard 16000 samples.".into()),
            ]
        );
        // A later key release (`stop`) for the already-finished session is a
        // no-op and emits nothing.
        assert!(run(&mut pipeline, vec![Event::Stop { session: 1 }]).is_empty());

        // If `stop` races ahead of the async limit callback on a recording that
        // already hit the ceiling, `limit_reached` is still reported first and
        // the trailing callback does nothing.
        let raced = run(
            &mut pipeline,
            vec![
                Event::Listen {
                    session: 2,
                    language: "de".into(),
                },
                Event::Stop { session: 2 },
            ],
        );
        assert_eq!(
            raced,
            [
                Report::limit_reached(2),
                Report::heard(2, " Heard 12000 samples.".into()),
            ]
        );
        let mut late = Vec::new();
        pipeline.limit_reached(2, &mut |report| late.push(report));
        assert!(late.is_empty());

        // A stale limit notification for an older session never disrupts the
        // current one, and hitting the cap on silence still answers cleanly.
        let _ = run(
            &mut pipeline,
            vec![Event::Listen {
                session: 3,
                language: "en".into(),
            }],
        );
        let mut stale = Vec::new();
        pipeline.limit_reached(2, &mut |report| stale.push(report));
        assert!(stale.is_empty());

        let mut silent = Vec::new();
        pipeline.limit_reached(3, &mut |report| silent.push(report));
        assert_eq!(
            silent,
            [Report::limit_reached(3), Report::heard(3, String::new())]
        );
        assert_eq!(
            log.borrow()
                .iter()
                .filter(|line| line.starts_with("transcribe"))
                .count(),
            2
        );
    }
}
