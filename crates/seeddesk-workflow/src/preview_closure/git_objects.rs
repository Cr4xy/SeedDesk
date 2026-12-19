//! A revision owns one lazy Git reader, rather than one process per blob.

use super::{SourceWalkRefusal, MAX_SOURCE_BYTES};
use anyhow::{ensure, Context, Result};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Stdio},
};

pub(super) struct Objects {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Objects {
    pub(super) fn start(repository: &Path) -> Result<Self> {
        let mut child = seeddesk_agent_git::own_repository_git(repository)?
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("start the revision's Git blob reader")?;
        let input = child.stdin.take().expect("Git stdin was piped");
        let output = BufReader::new(child.stdout.take().expect("Git stdout was piped"));
        Ok(Self {
            child,
            input,
            output,
        })
    }

    pub(super) fn read(&mut self, object: &str) -> Result<Vec<u8>> {
        ensure!(
            matches!(object.len(), 40 | 64) && object.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "Git listed an invalid blob object ID"
        );
        writeln!(self.input, "{object}").context("request a revision blob from Git")?;
        self.input
            .flush()
            .context("send the revision blob request")?;
        response(&mut self.output, object)
    }
}

impl Drop for Objects {
    fn drop(&mut self) {
        // Git has no work to preserve. Kill and join even after an incomplete
        // response, so a failed walk leaves neither a reader nor a pipe alive.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn response(reader: &mut impl BufRead, object: &str) -> Result<Vec<u8>> {
    let mut header = Vec::new();
    reader.by_ref().take(257).read_until(b'\n', &mut header)?;
    ensure!(
        header.len() <= 256 && header.ends_with(b"\n"),
        "Git returned an incomplete or oversized blob header"
    );
    let header = std::str::from_utf8(&header)?.trim_end_matches('\n');
    let fields = header.split(' ').collect::<Vec<_>>();
    ensure!(
        fields.len() == 3 && fields[0] == object && fields[1] == "blob",
        "Git returned a different or unavailable revision blob"
    );
    let size: usize = fields[2]
        .parse()
        .context("Git returned an invalid blob size")?;
    if size > MAX_SOURCE_BYTES {
        return Err(SourceWalkRefusal::from_source(anyhow::anyhow!(
            "revision blob is too large to classify as SeedDesk source"
        )));
    }
    let mut bytes = vec![0; size];
    reader
        .read_exact(&mut bytes)
        .context("Git returned an incomplete revision blob")?;
    let mut terminator = [0];
    reader.read_exact(&mut terminator)?;
    ensure!(
        terminator == *b"\n",
        "Git returned an invalid blob terminator"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::process::Command;

    #[test]
    fn responses_are_bounded_and_keep_binary_blob_boundaries() {
        let object = "a".repeat(40);
        let mut reader =
            Cursor::new(format!("{object} blob 3\na\0b\n{object} blob 0\n\n").into_bytes());
        assert_eq!(response(&mut reader, &object).unwrap(), b"a\0b");
        assert!(response(&mut reader, &object).unwrap().is_empty());
        for answer in [
            format!("{object} missing\n"),
            format!("{} blob 0\n\n", "b".repeat(40)),
            format!("{object} tree 0\n\n"),
            format!("{object} blob -1\n"),
            format!("{object} blob 3\nab"),
            format!("{object} blob 1\na!"),
            "x".repeat(257),
        ] {
            let error = response(&mut Cursor::new(answer), &object).unwrap_err();
            assert!(!error.is::<SourceWalkRefusal>(), "{error:#}");
        }
        assert!(response(
            &mut Cursor::new(format!("{object} blob {}\n", MAX_SOURCE_BYTES + 1)),
            &object
        )
        .unwrap_err()
        .is::<SourceWalkRefusal>());
    }

    #[test]
    fn one_reader_serves_many_objects_and_is_reaped_on_drop() {
        let repository = tempfile::tempdir().unwrap();
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .arg(repository.path())
            .status()
            .unwrap();
        assert!(status.success());
        let object = Command::new("git")
            .arg("-C")
            .arg(repository.path())
            .args(["hash-object", "-w", "--stdin"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(object.status.success());
        let object = std::str::from_utf8(&object.stdout).unwrap().trim();
        let mut reader = Objects::start(repository.path()).unwrap();
        let pid = reader.child.id();
        for _ in 0..3 {
            assert!(reader.read(object).unwrap().is_empty());
            assert_eq!(reader.child.id(), pid);
        }
        drop(reader);
        // `waitpid` returns -1 (`ECHILD`) for a reaped child even if the OS reuses the PID.
        assert_eq!(
            unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
    }
}
