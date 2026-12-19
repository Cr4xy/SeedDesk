use std::{
    os::fd::AsFd,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};
static NEXT: AtomicUsize = AtomicUsize::new(0);
pub struct Fixture {
    pub root: PathBuf,
    child: Child,
}
impl Default for Fixture {
    fn default() -> Self {
        Self::new()
    }
}
impl Fixture {
    // The startup deadline measures a real helper process, on the clock the
    // crate's own deadlines read: the crate is shared with repository apps,
    // so it reaches neither `seeddesk::clock` nor the test seal's hang guard.
    #[allow(clippy::disallowed_methods)]
    pub fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "sd-print-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let script = root.join("fixture.py");
        seeddesk_atomic_file::write(&script, include_bytes!("../fixture.py")).unwrap();
        let child = Command::new("/usr/bin/python3")
            .arg(script)
            .arg(&root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut fixture = Self { root, child };
        let until = Instant::now() + Duration::from_secs(5);
        let remaining = || {
            until
                .checked_duration_since(Instant::now())
                .filter(|remaining| !remaining.is_zero())
        };
        let marked = seeddesk_printing::wait::Changes::of(&fixture.root).unwrap();
        let exited = seeddesk_printing::wait::Process::of_child(&fixture.child).unwrap();
        while !fixture.root.join("ready").exists() {
            let announced = seeddesk_printing::wait::first_ready(
                &[
                    (marked.as_fd(), seeddesk_printing::wait::Interest::Readable),
                    (exited.as_fd(), seeddesk_printing::wait::Interest::Readable),
                ],
                &remaining,
            )
            .unwrap();
            assert!(
                fixture.child.try_wait().unwrap().is_none(),
                "fixture exited"
            );
            assert!(
                announced.is_some() || fixture.root.join("ready").exists(),
                "fixture startup deadline"
            );
            marked.forget().unwrap();
        }
        fixture
    }
    pub fn client(&self) -> seeddesk_printing::Client {
        seeddesk_printing::Client::at(self.root.join("cups.sock"), "fixture-user".into())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
