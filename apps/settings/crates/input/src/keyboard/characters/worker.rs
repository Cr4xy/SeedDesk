//! One finite shared worker lane; no process, service, idle timer or disk I/O.
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

use super::data::{cancelled, Dataset, Error, Page, Scalar};

#[derive(Default)]
pub(super) struct Session {
    closed: AtomicBool,
    data: Mutex<Option<Arc<Dataset>>>,
}

impl Session {
    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
        // Worker never holds this lock during decoding or scanning.
        self.data.lock().expect("character data cache").take();
    }

    fn data(&self, cancel: &AtomicBool) -> Result<Arc<Dataset>, Error> {
        cancelled(cancel)?;
        if let Some(data) = self.data.lock().expect("character data cache").as_ref() {
            return Ok(Arc::clone(data));
        }
        let data = Arc::new(Dataset::load(cancel)?);
        let mut cache = self.data.lock().expect("character data cache");
        cancelled(cancel)?;
        if self.closed.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        *cache = Some(Arc::clone(&data));
        Ok(data)
    }

    #[cfg(test)]
    pub fn fixture(data: Dataset) -> Self {
        Self {
            closed: AtomicBool::new(false),
            data: Mutex::new(Some(Arc::new(data))),
        }
    }

    #[cfg(test)]
    pub fn loaded(&self) -> bool {
        self.data.lock().unwrap().is_some()
    }

    #[cfg(test)]
    pub fn weak_data(&self) -> std::sync::Weak<Dataset> {
        Arc::downgrade(self.data.lock().unwrap().as_ref().unwrap())
    }
}

#[derive(Clone)]
pub(super) struct Request {
    pub identity: Arc<()>,
    pub session: Arc<Session>,
    pub cancel: Arc<AtomicBool>,
    pub typed: String,
    pub after: Option<Scalar>,
}

impl Request {
    pub fn run(&self) -> Result<Page, Error> {
        if self.session.closed.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let data = self.session.data(&self.cancel)?;
        let page = data.search(&self.typed, self.after, &self.cancel)?;
        cancelled(&self.cancel)?;
        Ok(page)
    }
}
