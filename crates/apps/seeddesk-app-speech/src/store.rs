//! Dictation stores models under `seeddesk/dictation` in account data; files are written to a temp
//! name, verified against size and SHA-256 before rename so final paths are verified, and only one
//! model is kept on disk at a time (completing one removes others).

use crate::models::{ModelFile, Published};
use seeddesk_app_storage::lock::{HeldLock, LockPurpose};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelProblem {
    Network,
    Disk,
    Damaged,
    Unreadable,
}

pub trait Fetch {
    fn fetch(
        &mut self,
        address: &str,
        size: u64,
        out: &mut dyn Write,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), ModelProblem>;
}

const DOWNLOAD: LockPurpose = LockPurpose::named("speech_model_download");

#[derive(Clone)]
pub struct Store {
    root: PathBuf,
}

struct Hashing<'a> {
    file: &'a mut File,
    hash: Sha256,
}

impl Write for Hashing<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.file.write(bytes)?;
        self.hash.update(&bytes[..written]);
        Ok(written)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Store {
    pub fn of_account(folder: &str) -> Option<Self> {
        let data = seeddesk_app_storage::homes::Home::Data.of_session()?;
        Some(Self::at(data.join("seeddesk").join(folder)))
    }

    pub fn at(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn directory(&self, model: &dyn Published) -> PathBuf {
        self.root.join(model.directory())
    }

    pub fn path(&self, model: &dyn Published, file: &ModelFile) -> PathBuf {
        self.directory(model).join(file.name)
    }

    pub fn complete(&self, model: &dyn Published) -> bool {
        model.files().iter().all(|file| {
            fs::metadata(self.path(model, file)).is_ok_and(|found| found.len() == file.size)
        })
    }

    /// Download whatever of `model` is missing, telling `progress` the bytes
    /// of the whole model that are here so far and its total.
    pub fn fetch(
        &self,
        model: &dyn Published,
        fetch: &mut dyn Fetch,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), ModelProblem> {
        let directory = self.directory(model);
        fs::create_dir_all(&directory).map_err(|_| ModelProblem::Disk)?;
        // Two helpers starting at once download one copy between them.
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(directory.join(".lock"))
            .map_err(|_| ModelProblem::Disk)?;
        let lock = HeldLock::exclusive_for(lock, DOWNLOAD).map_err(|_| ModelProblem::Disk)?;
        let total = model.size();
        let mut here = 0;
        for file in model.files() {
            let path = self.path(model, &file);
            if fs::metadata(&path).is_ok_and(|found| found.len() == file.size) {
                here += file.size;
                progress(here, total);
                continue;
            }
            let partial = directory.join(format!("{}.part", file.name));
            let result = self.fetch_file(model, &file, &partial, fetch, &mut |written| {
                progress(here + written.min(file.size), total);
            });
            if let Err(problem) = result {
                let _ = fs::remove_file(&partial);
                return Err(problem);
            }
            fs::rename(&partial, &path).map_err(|_| ModelProblem::Disk)?;
            here += file.size;
        }
        drop(lock);
        self.keep_only(model);
        Ok(())
    }

    fn fetch_file(
        &self,
        model: &dyn Published,
        file: &ModelFile,
        partial: &Path,
        fetch: &mut dyn Fetch,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), ModelProblem> {
        // Streamed in place under a temporary name, then verified and renamed:
        // the rename is what makes the file appear whole.
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt a download written under a temporary name and renamed once verified
        let mut out = File::create(partial).map_err(|_| ModelProblem::Disk)?;
        let mut hashing = Hashing {
            file: &mut out,
            hash: Sha256::new(),
        };
        fetch.fetch(&model.address(file), file.size, &mut hashing, progress)?;
        let digest = hex(&hashing.hash.finalize_reset());
        out.sync_all().map_err(|_| ModelProblem::Disk)?;
        let length = out.metadata().map_err(|_| ModelProblem::Disk)?.len();
        if length != file.size || digest != file.sha256 {
            return Err(ModelProblem::Damaged);
        }
        Ok(())
    }

    fn keep_only(&self, model: &dyn Published) {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_name() != model.directory() {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }

    pub fn forget(&self, model: &dyn Published) {
        let _ = fs::remove_dir_all(self.directory(model));
    }

    pub fn remove_all(&self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The product's fetcher: the shared HTTP client, with patience for a large
/// file on a slow line and a limit of exactly the published size.
pub struct Network {
    client: seeddesk_app_network::http::Client,
}

impl Network {
    pub fn new(agent: &str) -> Self {
        Self {
            client: seeddesk_app_network::http::Client::builder(agent)
                .patience(std::time::Duration::from_secs(60 * 60))
                .build(),
        }
    }
}

impl Fetch for Network {
    fn fetch(
        &mut self,
        address: &str,
        size: u64,
        out: &mut dyn Write,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), ModelProblem> {
        let response = self
            .client
            .get(address)
            .limit(size)
            .send()
            .and_then(seeddesk_app_network::http::Response::successful)
            .map_err(|failure| {
                eprintln!("speech: the model download failed: {failure}");
                ModelProblem::Network
            })?;
        match response.save(&mut &mut *out, progress) {
            Err(error) => {
                eprintln!("speech: the model could not be written: {error}");
                Err(ModelProblem::Disk)
            }
            Ok(Err(failure)) => {
                eprintln!("speech: the model download failed: {failure}");
                Err(ModelProblem::Network)
            }
            Ok(Ok(_)) => Ok(()),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::models::{Model, Size};
    use std::collections::HashMap;

    #[derive(Default)]
    pub struct Table {
        pub files: HashMap<String, Vec<u8>>,
        pub asked: Vec<String>,
    }

    impl Fetch for Table {
        fn fetch(
            &mut self,
            address: &str,
            _size: u64,
            out: &mut dyn Write,
            progress: &mut dyn FnMut(u64),
        ) -> Result<(), ModelProblem> {
            self.asked.push(address.to_owned());
            let bytes = self.files.get(address).ok_or(ModelProblem::Network)?;
            for (at, piece) in bytes.chunks(1000).enumerate() {
                out.write_all(piece).map_err(|_| ModelProblem::Disk)?;
                progress(((at + 1) * 1000).min(bytes.len()) as u64);
            }
            Ok(())
        }
    }

    pub fn model_of(contents: [&'static [u8]; 3]) -> Model {
        fn file(name: &'static str, bytes: &'static [u8]) -> ModelFile {
            let digest: &'static str = Box::leak(hex(&Sha256::digest(bytes)).into_boxed_str());
            ModelFile {
                name,
                path: name,
                size: bytes.len() as u64,
                sha256: digest,
            }
        }
        Model {
            directory: "test-model",
            repository: "test/model",
            revision: "0000000000000000000000000000000000000000",
            alignment: &[],
            tokenizer: file("tokenizer.json", contents[0]),
            encoder: file("encoder.onnx", contents[1]),
            decoder: file("decoder.onnx", contents[2]),
        }
    }

    fn serving(model: &Model, contents: [&[u8]; 3]) -> Table {
        let mut table = Table::default();
        for (file, bytes) in model.files().iter().zip(contents) {
            table.files.insert(model.address(file), bytes.to_vec());
        }
        table
    }

    fn scratch() -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "dictation-store-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&directory);
        directory
    }

    #[test]
    fn a_model_is_downloaded_verified_and_kept_alone() {
        let root = scratch();
        let store = Store::at(root.clone());
        fs::create_dir_all(root.join("whisper-tiny")).unwrap();
        let contents: [&'static [u8]; 3] = [b"{tokens}", &[7; 2500], &[9; 4100]];
        let model = model_of(contents);
        let mut table = serving(&model, contents);
        let mut told = Vec::new();
        store
            .fetch(&model, &mut table, &mut |done, total| {
                told.push((done, total))
            })
            .expect("served whole");
        assert!(store.complete(&model));
        assert_eq!(told.last(), Some(&(6608, 6608)));
        assert!(told.windows(2).all(|pair| pair[0].0 <= pair[1].0));
        assert!(
            !root.join("whisper-tiny").exists(),
            "one model is kept at a time"
        );

        table.asked.clear();
        store.fetch(&model, &mut table, &mut |_, _| {}).unwrap();
        assert!(table.asked.is_empty());

        store.remove_all();
        assert!(!root.exists());
    }

    #[test]
    fn a_damaged_or_missing_download_leaves_nothing_under_its_own_name() {
        let root = scratch();
        let store = Store::at(root.clone());
        let contents: [&'static [u8]; 3] = [b"{tokens}", &[7; 2500], &[9; 4100]];
        let model = model_of(contents);
        let mut table = serving(&model, [b"{tokens}", &[7; 2500], &[8; 4100]]);
        assert_eq!(
            store.fetch(&model, &mut table, &mut |_, _| {}),
            Err(ModelProblem::Damaged)
        );
        assert!(!store.complete(&model));
        assert!(!store.path(&model, &model.decoder).exists());
        assert!(!root.join("test-model/decoder.onnx.part").exists());
        assert!(store.path(&model, &model.encoder).exists());
        let mut empty = Table::default();
        assert_eq!(
            store.fetch(&model, &mut empty, &mut |_, _| {}),
            Err(ModelProblem::Network)
        );
        assert_eq!(empty.asked, [model.address(&model.decoder)]);
        store.remove_all();
    }

    #[test]
    fn the_account_store_is_below_the_data_directory() {
        let model = Model::of(Size::Balanced);
        let store = Store::at(PathBuf::from(
            "/home/somebody/.local/share/seeddesk/dictation",
        ));
        assert_eq!(
            store.path(&model, &model.decoder),
            Path::new("/home/somebody/.local/share/seeddesk/dictation/whisper-base/decoder.onnx")
        );
    }
}
