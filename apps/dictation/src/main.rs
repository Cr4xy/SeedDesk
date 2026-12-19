//! Background dictation helper driven by the desktop's dictation watch: opens no window, cannot
//! read or send keys, and only returns transcribed words.
//! Speech models are verified against published SHA-256 before use, and nothing the person says
//! leaves the computer.

mod pipeline;
mod protocol;

use pipeline::{Microphone, Models, Pipeline, Recogniser, Recorded, Recording};
use protocol::{Event, ModelChoice, ModelProblem, Report};
use seeddesk_app_services::desktop_service;
use seeddesk_app_speech::models::Model;
use seeddesk_app_speech::store::{self, Store};
use seeddesk_app_speech::{audio, whisper};
use seeddesk_sound as sound;
use std::process::ExitCode;
use std::sync::mpsc;

/// The longest one dictation may be: two minutes of 48 kHz 16-bit stereo.
/// Reaching it closes the microphone and finishes the dictation automatically.
const MOST_RECORDED_BYTES: usize = 2 * 60 * audio::RECORDED_RATE * 4;

enum Work {
    Watch(Event),
    LimitReached { session: u64 },
}

fn main() -> ExitCode {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    if arguments == ["--seeddesk-build-id"] {
        println!("{}", seeddesk_app_storage::build_identity::build_id());
        return ExitCode::SUCCESS;
    }
    if !arguments.is_empty() {
        eprintln!("dictation is started by the desktop and takes no arguments");
        return ExitCode::from(2);
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dictation: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let store = Store::of_account("dictation").ok_or("the account has no data directory")?;
    let mut watch = desktop_service::subscribe(&Report::watch().body())?;
    let (events, received) = mpsc::channel::<Work>();
    let limit_events = events.clone();
    // The pipeline downloads and recognises on a thread of its own, so the
    // watch is always read: a stop reaches a recording at once, and turning
    // dictation off ends a download in the middle.
    let worker_store = store.clone();
    std::thread::Builder::new()
        .name("dictation".into())
        .spawn(move || {
            let mut pipeline = Pipeline::new(
                Box::new(SystemMicrophone {
                    events: limit_events,
                }),
                Box::new(Downloaded {
                    store: worker_store,
                }),
            );
            for item in received {
                match item {
                    Work::Watch(event) => pipeline.handle(event, &mut tell_desktop),
                    Work::LimitReached { session } => {
                        pipeline.limit_reached(session, &mut tell_desktop);
                    }
                }
            }
        })
        .map_err(|error| format!("the dictation worker could not start: {error}"))?;
    loop {
        // A closed watch is the desktop finishing with this helper.
        let Ok(message) = watch.next_message() else {
            return Ok(());
        };
        match Event::read(message) {
            Ok(Event::Quit { remove }) => {
                if remove {
                    store.remove_all();
                }
                return Ok(());
            }
            Ok(event) => {
                if events.send(Work::Watch(event)).is_err() {
                    return Err("the dictation worker stopped".into());
                }
            }
            Err(error) => eprintln!("dictation: {error}"),
        }
    }
}

/// Send one report. The desktop's answer says whether it took it; a refusal
/// changes nothing here, because the desktop is the one that decides.
fn tell_desktop(report: Report) {
    if let Err(failure) = desktop_service::call_for_answer(&report.body()) {
        eprintln!(
            "dictation: the desktop did not answer: {}",
            failure.reason()
        );
    }
}

struct SystemMicrophone {
    events: mpsc::Sender<Work>,
}

struct SystemRecording(sound::microphone::Microphone);

impl Microphone for SystemMicrophone {
    fn record(&mut self, session: u64) -> Box<dyn Recording> {
        let events = self.events.clone();
        Box::new(SystemRecording(
            sound::microphone::Microphone::record_with_limit(
                sound::socket_path(),
                sound::Client {
                    name: "Dictation",
                    id: "org.seeddesk.Dictation",
                    icon: None,
                },
                "Dictation",
                MOST_RECORDED_BYTES,
                move || {
                    let _ = events.send(Work::LimitReached { session });
                },
            ),
        ))
    }
}

impl Recording for SystemRecording {
    fn finish(self: Box<Self>) -> Option<Recorded> {
        match self.0.finish_captured() {
            Ok(captured) => Some(Recorded {
                samples: audio::listened(&captured.bytes),
                limit_reached: captured.limit_reached,
            }),
            Err(sound::microphone::Refusal::NoMicrophone) => None,
            Err(sound::microphone::Refusal::Failed(error)) => {
                eprintln!("dictation: the microphone could not be recorded: {error}");
                None
            }
        }
    }
}

impl Recogniser for whisper::Whisper {
    fn transcribe(&mut self, samples: &[f32], language: &str) -> Result<String, String> {
        whisper::Whisper::transcribe(self, samples, language)
    }
}

struct Downloaded {
    store: Store,
}

impl Models for Downloaded {
    fn prepare(
        &mut self,
        choice: ModelChoice,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), ModelProblem> {
        let model = Model::of(choice.size());
        if self.store.complete(&model) {
            return Ok(());
        }
        self.store.fetch(
            &model,
            &mut store::Network::new("SeedDesk-Dictation/1"),
            progress,
        )
    }

    fn open(&mut self, choice: ModelChoice) -> Result<Box<dyn Recogniser>, ModelProblem> {
        let model = Model::of(choice.size());
        whisper::Whisper::open(
            &self.store.path(&model, &model.encoder),
            &self.store.path(&model, &model.decoder),
            &self.store.path(&model, &model.tokenizer),
        )
        .map(|whisper| Box::new(whisper) as Box<dyn Recogniser>)
        .map_err(|error| {
            eprintln!("dictation: the speech model could not be opened: {error}");
            ModelProblem::Unreadable
        })
    }

    fn forget(&mut self, choice: ModelChoice) {
        self.store.forget(&Model::of(choice.size()));
    }
}
