use super::INCR_CHUNK_SIZE;
use std::io;

#[derive(Debug, Default)]
pub(super) struct OutgoingStream {
    pub data: Vec<u8>,
    pub incr: bool,
    outstanding: bool,
    eof: bool,
    finished: bool,
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    Read,
    Wait,
    Announce,
    Publish,
    Done,
}
impl OutgoingStream {
    pub fn read(&mut self, mut read: impl FnMut(&mut [u8]) -> io::Result<usize>) -> io::Result<Step> {
        if self.outstanding {
            return Ok(Step::Wait);
        }
        if self.eof {
            return Ok(self.publish());
        }
        let mut bytes = [0; INCR_CHUNK_SIZE];
        let len = match read(&mut bytes[..INCR_CHUNK_SIZE - self.data.len()]) {
            Ok(len) => len,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
                return Ok(Step::Read)
            }
            Err(e) => return Err(e),
        };
        self.data.extend_from_slice(&bytes[..len]);
        self.eof = len == 0;
        if !self.incr && self.data.len() == INCR_CHUNK_SIZE {
            self.incr = true;
            self.outstanding = true;
            return Ok(Step::Announce);
        }
        if self.incr || self.eof {
            return Ok(self.publish());
        }
        Ok(Step::Read)
    }
    fn publish(&mut self) -> Step {
        self.outstanding = true;
        self.finished = self.eof && self.data.is_empty();
        Step::Publish
    }
    pub fn acknowledge(&mut self) -> Step {
        if !self.outstanding {
            return Step::Read;
        }
        self.outstanding = false;
        if self.finished {
            return Step::Done;
        }
        if !self.data.is_empty() || self.eof {
            self.publish()
        } else {
            Step::Read
        }
    }
}

#[cfg(test)]
mod tests;
