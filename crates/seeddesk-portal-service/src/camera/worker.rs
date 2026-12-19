//! Scoped watcher-thread ownership and stop/refresh signalling.

use seeddesk_wait::{Flag, Wake};
use std::{io, sync::Arc, thread::JoinHandle};

pub struct Control {
    pub stop: Flag,
    pub refresh: Wake,
}

impl Control {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            stop: Flag::new()?,
            refresh: Wake::new()?,
        })
    }

    pub fn cancel(&self) {
        self.stop.raise();
    }
}

pub struct Worker {
    control: Arc<Control>,
    join: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn start(task: impl FnOnce(Arc<Control>) + Send + 'static) -> io::Result<Self> {
        let control = Arc::new(Control::new()?);
        let worker = Arc::clone(&control);
        let join = std::thread::Builder::new()
            .name("seeddesk-camera-watcher".to_owned())
            .spawn(move || task(worker))?;
        Ok(Self {
            control,
            join: Some(join),
        })
    }

    pub fn refresh(&self) {
        let _ = self.control.refresh.wake();
    }

    pub fn is_running(&self) -> bool {
        !self.control.stop.is_raised() && self.join.as_ref().is_some_and(|join| !join.is_finished())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.control.cancel();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}
