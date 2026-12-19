//! Compatibility frames read back off the window thread so GPU waits never block input or close.
//! The worker owns its device/queue handles and finishes and drops the at-most-one in-flight frame
//! without lending window memory or waiting on presenter drop.

use std::{
    io, panic,
    sync::{mpsc, Arc},
    thread,
    time::Duration,
};

use crate::{validate_shared_memory, wgpu, FrameError, SharedMemory};

/// What the worker calls once it has finished, or failed to finish, a frame.
pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

type Run = Box<dyn FnOnce() + Send>;

type Completion = Result<ReadyFrame, String>;

const FINISH_WAIT: Duration = Duration::from_secs(60);

const STOPPED: &str = "the GPU bridge stopped before it finished a frame";

/// Tightly packed XRGB8888 pixel rows from a finished compatibility frame. Size reflects submission
/// time; discard if the window resized since.
#[derive(Debug, PartialEq, Eq)]
pub struct ReadyFrame {
    pixels: Vec<u8>,
    width: u32,
    height: u32,
}

impl ReadyFrame {
    fn new(pixels: Vec<u8>, width: u32, height: u32) -> Result<Self, String> {
        let wanted = u64::from(width) * 4 * u64::from(height);
        if pixels.len() as u64 != wanted {
            return Err("the GPU bridge read back a frame of the wrong size".to_owned());
        }
        Ok(Self {
            pixels,
            width,
            height,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn fits(&self, width: u32, height: u32) -> bool {
        self.width == width && self.height == height
    }

    pub fn copy_to(&self, canvas: SharedMemory<'_>) -> Result<(), FrameError> {
        let row_bytes = validate_shared_memory(&canvas, self.width, self.height)?;
        if row_bytes == 0 {
            return Ok(());
        }
        for (row, source) in self.pixels.chunks_exact(row_bytes).enumerate() {
            let start = row * canvas.stride;
            canvas.bytes[start..start + row_bytes].copy_from_slice(source);
        }
        Ok(())
    }
}

struct Job<W> {
    work: W,
    width: u32,
    height: u32,
    wake: Option<Wake>,
}

pub(crate) struct Bridge<W> {
    jobs: mpsc::Sender<Job<W>>,
    answers: mpsc::Receiver<Completion>,
    #[cfg(any(test, feature = "test-support"))]
    worker: Option<BridgeWorkerCompletion>,
    outstanding: bool,
    finished: Option<Completion>,
    /// Set by the first frame that failed; the bridge takes none after it.
    failed: bool,
}

impl<W: Send + 'static> Bridge<W> {
    pub(crate) fn start(
        finish: impl FnMut(W, u32, u32) -> Result<Vec<u8>, String> + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_on(
            |run| {
                thread::Builder::new()
                    .name("gpu-bridge".to_owned())
                    .spawn(run)
            },
            finish,
        )
    }

    /// [`Bridge::start`] on a thread `spawn` starts. A worker that cannot
    /// be started drops `finish`, and everything it holds, before this
    /// answers.
    fn start_on(
        spawn: impl FnOnce(Run) -> io::Result<thread::JoinHandle<()>>,
        mut finish: impl FnMut(W, u32, u32) -> Result<Vec<u8>, String> + Send + 'static,
    ) -> io::Result<Self> {
        let (jobs, waiting) = mpsc::channel::<Job<W>>();
        let (answer, answers) = mpsc::channel::<Completion>();
        let run: Run = Box::new(move || {
            // The loop ends once the window's side has gone; `finish`, and
            // the device it holds, are let go of here, on this thread.
            for Job {
                work,
                width,
                height,
                wake,
            } in waiting
            {
                let finished =
                    panic::catch_unwind(panic::AssertUnwindSafe(|| finish(work, width, height)))
                        .unwrap_or_else(|_| {
                            Err("the GPU bridge failed while finishing a frame".to_owned())
                        })
                        .and_then(|pixels| ReadyFrame::new(pixels, width, height));
                if answer.send(finished).is_err() {
                    break;
                }
                if let Some(wake) = wake {
                    wake();
                }
            }
        });
        let worker = spawn(run)?;
        #[cfg(not(any(test, feature = "test-support")))]
        drop(worker);
        Ok(Self {
            jobs,
            answers,
            #[cfg(any(test, feature = "test-support"))]
            worker: Some(BridgeWorkerCompletion { worker }),
            outstanding: false,
            finished: None,
            failed: false,
        })
    }

    /// Take the existing worker's join handle once, before dropping the
    /// window's side. Dropping either side of this handoff never waits.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn take_worker_completion(&mut self) -> Option<BridgeWorkerCompletion> {
        self.worker.take()
    }

    pub(crate) fn admit(&mut self) -> Result<(), FrameError> {
        self.receive();
        if self.failed {
            return Err(FrameError::Fatal(
                "the GPU bridge takes no frame after one failed".to_owned(),
            ));
        }
        if self.outstanding {
            return Err(FrameError::Fatal(
                "a GPU frame is still being finished; wait until it is ready".to_owned(),
            ));
        }
        Ok(())
    }

    /// Hand the worker one frame of this size, after [`Bridge::admit`].
    pub(crate) fn hand_over(
        &mut self,
        work: W,
        width: u32,
        height: u32,
        wake: Option<Wake>,
    ) -> Result<(), FrameError> {
        self.admit()?;
        self.jobs
            .send(Job {
                work,
                width,
                height,
                wake,
            })
            .map_err(|_| {
                self.failed = true;
                FrameError::Fatal(STOPPED.to_owned())
            })?;
        self.outstanding = true;
        Ok(())
    }

    fn receive(&mut self) {
        if !self.outstanding {
            return;
        }
        match self.answers.try_recv() {
            Ok(answer) => self.answered(answer),
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => self.answered(Err(STOPPED.to_owned())),
        }
    }

    fn answered(&mut self, answer: Completion) {
        self.outstanding = false;
        self.failed |= answer.is_err();
        self.finished = Some(answer);
    }

    pub(crate) fn pending(&mut self) -> bool {
        self.receive();
        self.outstanding
    }

    pub(crate) fn finished(&mut self) -> bool {
        self.receive();
        self.finished.is_some()
    }

    pub(crate) fn take(&mut self) -> Result<Option<ReadyFrame>, FrameError> {
        self.receive();
        match self.finished.take() {
            None => Ok(None),
            Some(Ok(ready)) => Ok(Some(ready)),
            Some(Err(trouble)) => Err(FrameError::Fatal(trouble)),
        }
    }

    /// Keep a taken frame that could not be shown for the next
    /// [`Bridge::take`], unless a newer answer has come back since.
    pub(crate) fn keep(&mut self, ready: ReadyFrame) {
        self.receive();
        if self.finished.is_none() {
            self.finished = Some(Ok(ready));
        }
    }

    pub(crate) fn wait(&mut self) -> Result<Option<ReadyFrame>, FrameError> {
        if self.outstanding {
            let answer = self
                .answers
                .recv()
                .unwrap_or_else(|_| Err(STOPPED.to_owned()));
            self.answered(answer);
        }
        self.take()
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub(crate) struct Gate(std::sync::Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>);

#[cfg(any(test, feature = "test-support"))]
impl Gate {
    pub(crate) fn hold(&self) -> BridgeHold {
        let (took, taken) = mpsc::channel();
        let (release, released) = mpsc::channel();
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((took, released));
        BridgeHold { taken, release }
    }

    fn pass(&self) {
        let held = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((took, release)) = held {
            let _ = took.send(());
            // Answered by the hold being released or dropped.
            let _ = release.recv();
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn gated<W>(
    gate: Arc<Gate>,
    mut finish: impl FnMut(W, u32, u32) -> Result<Vec<u8>, String> + Send + 'static,
) -> impl FnMut(W, u32, u32) -> Result<Vec<u8>, String> + Send + 'static {
    move |work, width, height| {
        gate.pass();
        finish(work, width, height)
    }
}

/// Detaches on drop; only `join` waits for worker exit and destruction of its captured device,
/// queue, and closure. A finished frame or wake does not establish cleanup.
#[cfg(any(test, feature = "test-support"))]
#[must_use = "join after dropping the presenter and releasing any held frame"]
pub struct BridgeWorkerCompletion {
    worker: thread::JoinHandle<()>,
}

#[cfg(any(test, feature = "test-support"))]
impl BridgeWorkerCompletion {
    /// Must drop the presenter and release any `BridgeHold` first or `join` deadlocks waiting for
    /// the worker loop or held frame. Test cleanup only; returns the panic payload if the worker
    /// panicked outside frame finish.
    pub fn join(self) -> thread::Result<()> {
        self.worker.join()
    }
}

/// Channel barrier (not timer) holding the worker on one frame so tests can verify window input and
/// close never block on the GPU. Releasing or dropping lets the frame finish; use
/// `BridgeWorkerCompletion::join` after dropping the presenter to observe cleanup.
#[cfg(any(test, feature = "test-support"))]
#[must_use = "the worker is held until this is released or dropped"]
pub struct BridgeHold {
    taken: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
}

#[cfg(any(test, feature = "test-support"))]
impl BridgeHold {
    /// Blocks until the worker takes and holds the frame; requires a frame already handed over via
    /// `Presenter::submit_bridge`.
    pub fn wait_until_held(&self) {
        let _ = self.taken.recv();
    }

    pub fn release(self) {
        let _ = self.release.send(());
    }
}

pub(crate) struct Readback {
    pub(crate) commands: wgpu::CommandBuffer,
    pub(crate) buffer: wgpu::Buffer,
    pub(crate) padded_stride: u32,
}

/// What finishes each [`Readback`] on the worker, holding the device and
/// queue for as long as the worker runs.
pub(crate) fn finisher(
    device: wgpu::Device,
    queue: wgpu::Queue,
    label: String,
) -> impl FnMut(Readback, u32, u32) -> Result<Vec<u8>, String> + Send + 'static {
    move |readback: Readback, width: u32, height: u32| {
        finish(&device, &queue, &label, readback, width, height)
    }
}

fn finish(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    readback: Readback,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    let Readback {
        commands,
        buffer,
        padded_stride,
    } = readback;
    let submission = queue.submit([commands]);
    let slice = buffer.slice(..);
    let (sender, receiver) = mpsc::sync_channel(1);
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = sender.send(result);
    });
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(FINISH_WAIT),
        })
        .map_err(|error| format!("the GPU stopped while copying a {label} frame: {error}"))?;
    receiver
        .recv()
        .map_err(|_| format!("the GPU did not finish copying the {label} frame"))?
        .map_err(|error| format!("the GPU frame could not be read for the CPU canvas: {error}"))?;
    let row_bytes = width as usize * 4;
    let source_stride = padded_stride as usize;
    let mut pixels = Vec::with_capacity(row_bytes * height as usize);
    {
        let mapped = slice.get_mapped_range().map_err(|error| {
            buffer.unmap();
            format!("the GPU frame mapping could not be read: {error}")
        })?;
        for row in 0..height as usize {
            let start = row * source_stride;
            pixels.extend_from_slice(&mapped[start..start + row_bytes]);
        }
    }
    buffer.unmap();
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{mpsc, Arc},
        thread,
    };

    use super::{gated, Bridge, Gate, ReadyFrame, Wake};
    use crate::{vulkan_instance, wgpu, FrameError, Options, Presenter, SharedMemory};

    type Answer = Result<Vec<u8>, String>;

    fn held() -> (Bridge<u8>, mpsc::Sender<Answer>, mpsc::Receiver<u8>) {
        let (answer, answers) = mpsc::channel::<Answer>();
        let (took, taken) = mpsc::channel();
        let bridge = Bridge::start(move |work: u8, _, _| {
            let _ = took.send(work);
            answers
                .recv()
                .unwrap_or_else(|_| Err("the test stopped answering".to_owned()))
        })
        .expect("a test worker starts");
        (bridge, answer, taken)
    }

    fn waker() -> (Wake, mpsc::Receiver<()>) {
        let (woke, woken) = mpsc::channel();
        let wake: Wake = Arc::new(move || {
            let _ = woke.send(());
        });
        (wake, woken)
    }

    struct Receipt(mpsc::Sender<thread::ThreadId>);

    impl Drop for Receipt {
        fn drop(&mut self) {
            let _ = self.0.send(thread::current().id());
        }
    }

    #[test]
    fn a_held_frame_stays_pending_and_refuses_another_until_it_is_answered() {
        let (mut bridge, answer, taken) = held();
        let (wake, woken) = waker();
        bridge
            .hand_over(7, 2, 1, Some(wake))
            .expect("an idle bridge");
        assert_eq!(taken.recv(), Ok(7), "the worker holds the frame");
        assert!(bridge.pending());
        assert!(!bridge.finished());
        assert_eq!(bridge.take(), Ok(None));
        assert!(
            matches!(bridge.hand_over(8, 2, 1, None), Err(FrameError::Fatal(_))),
            "one frame is out at a time"
        );
        assert!(woken.try_recv().is_err(), "nothing woke the loop yet");

        answer.send(Ok(vec![1, 2, 3, 4, 5, 6, 7, 8])).expect("held");
        woken.recv().expect("the answer wakes the loop");
        assert!(!bridge.pending());
        assert!(bridge.finished());
        let ready = bridge.take().expect("finished").expect("a frame");
        assert!(ready.fits(2, 1) && !ready.fits(2, 2));
        let mut canvas = [0xaa; 12];
        ready
            .copy_to(SharedMemory::new(&mut canvas, 12))
            .expect("the canvas holds the frame");
        assert_eq!(canvas, [1, 2, 3, 4, 5, 6, 7, 8, 0xaa, 0xaa, 0xaa, 0xaa]);
        assert_eq!(bridge.take(), Ok(None), "a frame is taken once");
        bridge.admit().expect("the bridge takes the next frame");
    }

    #[test]
    fn a_kept_frame_waits_for_the_next_try_unless_a_newer_one_came() {
        let (mut bridge, answer, taken) = held();
        bridge.hand_over(1, 1, 1, None).expect("idle");
        answer.send(Ok(vec![1; 4])).expect("held");
        let first = bridge.wait().expect("finished").expect("a frame");
        bridge.keep(first);
        let first = bridge.take().expect("kept").expect("the kept frame");
        assert_eq!(first, ReadyFrame::new(vec![1; 4], 1, 1).expect("fits"));

        let (wake, woken) = waker();
        bridge.hand_over(2, 1, 1, Some(wake)).expect("idle again");
        answer.send(Ok(vec![2; 4])).expect("held");
        assert_eq!(taken.recv(), Ok(1));
        assert_eq!(taken.recv(), Ok(2));
        woken.recv().expect("the newer frame is finished");
        bridge.keep(first);
        let newest = bridge.take().expect("finished").expect("a frame");
        assert_eq!(newest.pixels, vec![2; 4], "the newer frame wins");

        let mut small = [0; 3];
        assert!(newest.copy_to(SharedMemory::new(&mut small, 4)).is_err());
        assert!(ReadyFrame::new(vec![0; 5], 1, 1).is_err());
    }

    #[test]
    fn a_failed_or_panicking_frame_is_answered_once_and_ends_the_bridge() {
        let (mut bridge, answer, _taken) = held();
        bridge.hand_over(1, 1, 1, None).expect("idle");
        answer
            .send(Err("the card stopped".to_owned()))
            .expect("held");
        assert_eq!(
            bridge.wait(),
            Err(FrameError::Fatal("the card stopped".to_owned()))
        );
        assert_eq!(bridge.take(), Ok(None), "the failure is answered once");
        assert!(matches!(bridge.admit(), Err(FrameError::Fatal(_))));

        let mut panicking = Bridge::start(|_: u8, _, _| -> Result<Vec<u8>, String> {
            panic!("a readback the test makes fail")
        })
        .expect("a test worker starts");
        let (wake, woken) = waker();
        panicking.hand_over(1, 1, 1, Some(wake)).expect("idle");
        woken.recv().expect("a failure wakes the loop too");
        assert!(matches!(panicking.take(), Err(FrameError::Fatal(_))));
        assert!(matches!(
            panicking.hand_over(2, 1, 1, None),
            Err(FrameError::Fatal(_))
        ));
    }

    #[test]
    fn a_worker_that_cannot_start_holds_nothing() {
        let (dropped, receipts) = mpsc::channel();
        let receipt = Receipt(dropped);
        let started = Bridge::<u8>::start_on(
            |_| Err(io::Error::other("no thread for the test")),
            move |_, _, _| {
                let _held = &receipt;
                Ok(Vec::new())
            },
        );
        assert!(started.is_err());
        assert_eq!(receipts.try_recv(), Ok(thread::current().id()));
    }

    #[test]
    fn the_worker_lets_go_of_its_device_on_its_own_thread_after_the_window() {
        let (dropped, receipts) = mpsc::channel();
        let receipt = Receipt(dropped);
        let (answer, answers) = mpsc::channel::<Answer>();
        let (took, taken) = mpsc::channel();
        let mut bridge = Bridge::start(move |work: u8, _, _| {
            let _held = &receipt;
            let _ = took.send(work);
            answers
                .recv()
                .unwrap_or_else(|_| Err("the test stopped answering".to_owned()))
        })
        .expect("a test worker starts");
        bridge.hand_over(1, 1, 1, None).expect("idle");
        assert_eq!(taken.recv(), Ok(1));
        drop(bridge);
        assert!(
            receipts.try_recv().is_err(),
            "the worker still holds its device while it finishes the frame"
        );
        answer.send(Ok(vec![0; 4])).expect("held");
        let on = receipts.recv().expect("the worker lets go once it is done");
        assert_ne!(on, thread::current().id());
    }

    /// Closing never waits for a held frame. An explicit join after release
    /// certifies that the worker has destroyed its captures, even when the
    /// closed answer receiver makes it exit before waking the window.
    #[test]
    fn joining_after_nonwaiting_close_observes_worker_resource_destruction() {
        let (dropped, receipts) = mpsc::channel();
        let receipt = Receipt(dropped);
        let gate = Arc::new(Gate::default());
        let hold = gate.hold();
        let mut bridge = Bridge::start(gated(gate, move |_: (), _, _| {
            let _held = &receipt;
            Ok(vec![0; 4])
        }))
        .expect("a test worker starts");
        let completion = bridge
            .take_worker_completion()
            .expect("the actual worker can be joined");
        assert!(bridge.take_worker_completion().is_none(), "taken once");
        let (wake, woken) = waker();
        bridge.hand_over((), 1, 1, Some(wake)).expect("idle");
        hold.wait_until_held();

        // Returning here while release is still held proves close did not
        // wait for the frame. The captured resource must still be alive.
        drop(bridge);
        assert_eq!(receipts.try_recv(), Err(mpsc::TryRecvError::Empty));
        hold.release();
        completion.join().expect("the worker exits normally");
        let on = receipts
            .try_recv()
            .expect("joining already observed captured-resource destruction");
        assert_ne!(on, thread::current().id());
        assert_eq!(woken.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn a_vulkan_frame_is_finished_on_the_bridge_and_taken_when_ready() {
        let mut presenter = match Presenter::open(
            vulkan_instance(),
            None,
            Some("unit test has no Wayland surface".to_owned()),
            Options::new("GPU bridge test"),
            true,
        ) {
            Ok(presenter) => presenter,
            Err(error) => panic!("Vulkan rendering tests require the Vulkan loader and Mesa lavapipe software driver: {error}"),
        };
        let (woke, woken) = mpsc::channel();
        presenter.wake_with(move || {
            let _ = woke.send(());
        });
        for colour in [wgpu::Color::GREEN, wgpu::Color::BLUE] {
            assert!(!presenter.bridge_pending());
            let frame = presenter.acquire(3, 2).expect("acquire").expect("frame");
            let mut encoder =
                presenter
                    .device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("GPU bridge test"),
                    });
            {
                let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("GPU bridge test"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: frame.view(),
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(colour),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            }
            presenter
                .submit_bridge(frame, encoder)
                .expect("the bridge takes the frame");
            woken.recv().expect("the worker wakes the loop");
            assert!(presenter.bridge_finished());
            let ready = presenter
                .take_ready()
                .expect("the frame was finished")
                .expect("a frame");
            assert!(ready.fits(3, 2));
            let mut pixels = vec![0; 3 * 2 * 4];
            ready
                .copy_to(SharedMemory::new(&mut pixels, 12))
                .expect("the canvas holds the frame");
            let expected = if colour == wgpu::Color::GREEN {
                [0, 255, 0, 255]
            } else {
                [255, 0, 0, 255]
            };
            assert_eq!(&pixels[..4], &expected);
            assert_eq!(&pixels[20..24], &expected);
        }
    }

    #[test]
    fn a_frame_held_by_a_test_finishes_only_once_it_is_released() {
        let gate = Arc::new(Gate::default());
        let mut bridge =
            Bridge::start(gated(Arc::clone(&gate), |work: u8, _, _| Ok(vec![work; 4])))
                .expect("a test worker starts");
        let (wake, woken) = waker();
        let hold = gate.hold();
        bridge.hand_over(7, 1, 1, Some(wake)).expect("handed over");
        hold.wait_until_held();
        assert!(bridge.pending());
        assert_eq!(bridge.take(), Ok(None));
        hold.release();
        woken.recv().expect("the finished frame wakes the loop");
        assert!(!bridge.pending());
        let ready = bridge.take().expect("finished").expect("a frame");
        assert!(ready.fits(1, 1));
        // A hold is for one frame; the next one passes.
        let (wake, woken) = waker();
        bridge.hand_over(8, 1, 1, Some(wake)).expect("handed over");
        woken.recv().expect("the next frame is not held");
        assert!(bridge.take().expect("finished").is_some());
    }
}
