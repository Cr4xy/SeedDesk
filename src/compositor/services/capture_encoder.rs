//! One sleeping CPU worker, with loop-owned admission and publication.
use super::service_window_access::PendingWindowSnapshot;
use super::*;

pub(super) enum CaptureEncodeInput {
    Bytes(Vec<u8>),
    Pixels(ComposedRegion),
    ClipboardPixels(ClipboardCapturedPixels),
}
pub(super) struct ClipboardCapturedPixels {
    pub(super) region: ComposedRegion,
    pub(super) origin: ClipboardCaptureOrigin,
}
pub(super) enum ClipboardCaptureOrigin {
    Desktop {
        output: String,
        held_frame: Option<u64>,
    },
    Window {
        window: u64,
    },
}
struct ClipboardCaptureRecord {
    origin: ClipboardCaptureOrigin,
    width: u32,
    height: u32,
    displays: usize,
    bytes: usize,
}
impl ClipboardCaptureRecord {
    fn report(self) {
        let Self {
            origin,
            width,
            height,
            displays,
            bytes,
        } = self;
        match origin {
            ClipboardCaptureOrigin::Desktop {
                output,
                held_frame: Some(frame),
            } => {
                info!(event="clipboard_capture",output=%output,held_frame=frame,displays,width,height,bytes);
            }
            ClipboardCaptureOrigin::Desktop {
                output,
                held_frame: None,
            } => {
                info!(event="clipboard_capture",output=%output,displays,width,height,bytes);
            }
            ClipboardCaptureOrigin::Window { window } => {
                info!(
                    event = "clipboard_window_capture",
                    window, width, height, bytes
                );
            }
        }
    }
}
pub(super) struct EncodedClipboard {
    contents: BTreeMap<String, Arc<ClipboardPayload>>,
    mime_types: Vec<String>,
    captures: Vec<ClipboardCaptureRecord>,
}
pub(super) enum CaptureEncodeDestination {
    Clipboard { picture: u64 },
    Snapshot(Box<PendingWindowSnapshot>),
}
pub(super) struct CaptureEncodeJob {
    pub(super) destination: CaptureEncodeDestination,
    pub(super) inputs: Vec<(Vec<String>, CaptureEncodeInput)>,
}
pub(super) enum EncodedCaptureData {
    Clipboard(EncodedClipboard),
    Snapshot(String),
}
pub(super) struct FinishedCaptureEncoding {
    destination: CaptureEncodeDestination,
    result: std::result::Result<EncodedCaptureData, String>,
}
struct CaptureEncoderWorker {
    sender: Option<std::sync::mpsc::Sender<CaptureEncodeJob>>,
    worker: Option<seeddesk_wait::Thread<()>>,
}
impl Drop for CaptureEncoderWorker {
    fn drop(&mut self) {
        self.sender.take();
        // Runtime teardown happens after dispatch has ended. No loop callback joins.
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
pub(super) struct CaptureEncoder {
    worker: Option<CaptureEncoderWorker>,
    completion: channel::Sender<FinishedCaptureEncoding>,
    active: bool,
    pub(super) pending: Option<CaptureEncodeJob>,
    #[cfg(test)]
    pub(super) manual: bool,
    #[cfg(test)]
    held: Option<CaptureEncodeJob>,
}
impl CaptureEncoder {
    pub(super) fn new(completion: channel::Sender<FinishedCaptureEncoding>) -> Self {
        Self {
            worker: None,
            completion,
            active: false,
            pending: None,
            #[cfg(test)]
            manual: false,
            #[cfg(test)]
            held: None,
        }
    }
    pub(super) fn occupied(&self) -> bool {
        self.active || self.pending.is_some()
    }
    pub(super) fn prepare_worker(&mut self) -> Result<()> {
        #[cfg(test)]
        if self.manual {
            return Ok(());
        }
        if self.worker.is_some() {
            return Ok(());
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let completion = self.completion.clone();
        let worker = seeddesk_wait::spawn(
            thread::Builder::new().name("seeddesk-capture-encode".into()),
            move || {
                while let Ok(job) = receiver.recv() {
                    if completion.send(encode_capture_job(job)).is_err() {
                        break;
                    }
                }
            },
        )
        .context("The picture encoder could not start.")?;
        self.worker = Some(CaptureEncoderWorker {
            sender: Some(sender),
            worker: Some(worker),
        });
        Ok(())
    }
    pub(super) fn submit(&mut self, job: CaptureEncodeJob) -> Result<()> {
        self.prepare_worker()?;
        if self.active {
            ensure!(
                matches!(job.destination, CaptureEncodeDestination::Clipboard { .. }),
                "Another picture is still being prepared. Try again when it finishes."
            );
            self.pending = Some(job);
            return Ok(());
        }
        #[cfg(test)]
        if self.manual {
            self.active = true;
            self.held = Some(job);
            return Ok(());
        }
        self.worker
            .as_ref()
            .and_then(|worker| worker.sender.as_ref())
            .context("The picture encoder is unavailable.")?
            .send(job)
            .map_err(|_| anyhow!("The picture encoder stopped."))?;
        self.active = true;
        Ok(())
    }
    #[cfg(test)]
    pub(super) fn complete_manually(&mut self, failure: Option<&str>) {
        assert!(self.manual);
        let job = self.held.take().expect("one admitted encoding job");
        let finished = if let Some(error) = failure {
            FinishedCaptureEncoding {
                destination: job.destination,
                result: Err(error.into()),
            }
        } else {
            encode_capture_job(job)
        };
        self.completion.send(finished).unwrap();
    }
}

pub(super) fn encode_clipboard_inputs(
    inputs: Vec<(Vec<String>, CaptureEncodeInput)>,
) -> Result<EncodedClipboard> {
    let mut contents = BTreeMap::new();
    let mime_types = inputs
        .iter()
        .flat_map(|(aliases, _)| aliases.iter().cloned())
        .collect();
    let mut captures = Vec::new();
    for (aliases, input) in inputs {
        let bytes = match input {
            CaptureEncodeInput::Bytes(bytes) => bytes,
            CaptureEncodeInput::Pixels(region) => {
                png::encode_rgba(region.width, region.height, &region.pixels)
                    .context("The copied picture could not be prepared.")?
            }
            CaptureEncodeInput::ClipboardPixels(ClipboardCapturedPixels { region, origin }) => {
                let bytes = png::encode_rgba(region.width, region.height, &region.pixels)
                    .context("The copied picture could not be prepared.")?;
                captures.push(ClipboardCaptureRecord {
                    origin,
                    width: region.width,
                    height: region.height,
                    displays: region.displays,
                    bytes: bytes.len(),
                });
                bytes
            }
        };
        let payload = Arc::new(ClipboardPayload::from(bytes));
        for alias in aliases {
            contents.insert(alias, payload.clone());
        }
    }
    Ok(EncodedClipboard {
        contents,
        mime_types,
        captures,
    })
}
fn encode_capture_job(job: CaptureEncodeJob) -> FinishedCaptureEncoding {
    let mut destination = job.destination;
    let started = crate::clock::measurement();
    let result = match &mut destination {
        CaptureEncodeDestination::Clipboard { .. } => {
            encode_clipboard_inputs(job.inputs).map(EncodedCaptureData::Clipboard)
        }
        CaptureEncodeDestination::Snapshot(snapshot) => {
            use crate::window_access::timing::now_ns;
            let pixels = job.inputs.into_iter().next().map(|(_, input)| input);
            snapshot.timing.png_started_ns = now_ns();
            let png = match pixels {
                Some(CaptureEncodeInput::Pixels(region)) => {
                    png::encode_rgba(region.width, region.height, &region.pixels)
                        .context("The shared window could not be captured.")
                }
                _ => Err(anyhow!("The shared picture is unavailable.")),
            };
            snapshot.timing.png_finished_ns = now_ns();
            png.map(|png| {
                snapshot.timing.png_bytes = Some(png.len() as u64);
                snapshot.timing.base64_started_ns = now_ns();
                let encoded = crate::window_access::image_base64(&png);
                snapshot.timing.base64_finished_ns = now_ns();
                snapshot.timing.base64_bytes = Some(encoded.len() as u64);
                EncodedCaptureData::Snapshot(encoded)
            })
        }
    }
    .map_err(|error| format!("{error:#}"));
    info!(
        event = "capture_encoding_finished",
        elapsed_micros = crate::clock::measured_since(started).as_micros() as u64,
        succeeded = result.is_ok()
    );
    FinishedCaptureEncoding {
        destination,
        result,
    }
}
impl Runtime {
    pub(super) fn finish_capture_encoding(&mut self, finished: FinishedCaptureEncoding) {
        self.capture_encoder.active = false;
        match finished.destination {
            CaptureEncodeDestination::Clipboard { picture } => {
                if picture == self.wayland.clipboard_picture_job {
                    match finished.result {
                        Ok(EncodedCaptureData::Clipboard(encoded)) => {
                            self.publish_encoded_clipboard(
                                picture,
                                encoded.mime_types,
                                encoded.contents,
                            );
                            // A readback is not a completed copy. Report its PNG
                            // size only after every representation was encoded
                            // and this still-current selection was published.
                            for capture in encoded.captures {
                                capture.report();
                            }
                        }
                        Err(error) => {
                            error!(event="clipboard_selection_failed", %error, "the previous clipboard selection remains in force")
                        }
                        _ => unreachable!("clipboard encoding returned a window image"),
                    }
                }
            }
            CaptureEncodeDestination::Snapshot(snapshot) => {
                self.finish_window_snapshot(*snapshot, finished.result)
            }
        }
        if let Some(pending) = self.capture_encoder.pending.take() {
            if matches!(&pending.destination,CaptureEncodeDestination::Clipboard { picture } if *picture==self.wayland.clipboard_picture_job)
            {
                if let Err(error) = self.capture_encoder.submit(pending) {
                    error!(event="clipboard_selection_failed",%error,"the previous clipboard selection remains in force");
                }
            }
        }
    }
}
