//! The pipes of the data device: reading what another client writes, and writing what this client
//! offers, without ever blocking the UI thread.
//!
//! [`Reader`] and [`Writer`] are the incremental halves: each takes what the pipe has or takes now
//! and says whether it is pending, done or gave up, with a deadline and a size limit. A paste reads
//! through a [`Reader`] in a loop of its own (`clipboard.rs`). [`Transfers`] registers a pipe that
//! can't finish at once with the event loop: a writer lives there as a source until its pipe is
//! drained, its reader went away or its deadline passed, and the loop's timeout takes the nearest
//! deadline, so nothing runs at rest.

use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, OwnedFd},
    rc::Rc,
    time::{Duration, Instant},
};

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use smithay_client_toolkit::reexports::calloop::{
    Interest, LoopHandle, Mode, PostAction, RegistrationToken, generic::Generic,
};

use crate::state::State;

/// The most one call of a reader reads, so a source that floods can't hold the loop.
const READ_BUDGET: usize = 64 * 1024;

/// The most a copy waits for a reader to drain its pipe, in total.
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// How many writes wait on the loop at once; a request past that gets only what its pipe took at
/// once.
const MAX_WRITES: usize = 16;

/// Why a transfer gave up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GaveUp {
    TimedOut,
    TooLarge,
    Failed,
}

impl GaveUp {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::TimedOut => "timed out",
            Self::TooLarge => "too large",
            Self::Failed => "pipe failed",
        }
    }
}

/// Where a transfer is after a call.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Progress<T> {
    /// The pipe wasn't ready for more: wait for it.
    Pending,
    /// All of it went through.
    Done(T),
    GaveUp(GaveUp),
}

/// Reads a pipe until it ends, for at most `limit` bytes and until a deadline.
#[derive(Debug)]
pub(crate) struct Reader {
    bytes: Vec<u8>,
    deadline: Instant,
    limit: usize,
}

impl Reader {
    pub(crate) fn new(now: Instant, timeout: Duration, limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            deadline: now + timeout,
            limit,
        }
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Takes what `source`, a pipe that doesn't block, has now, up to a budget a call. A source
    /// that is over the limit or past the deadline when it has nothing more gave up.
    pub(crate) fn feed(&mut self, source: &mut impl Read, now: Instant) -> Progress<Vec<u8>> {
        let mut chunk = [0_u8; 8192];
        let mut budget = READ_BUDGET;
        while budget > 0 {
            match source.read(&mut chunk) {
                Ok(0) => return Progress::Done(std::mem::take(&mut self.bytes)),
                Ok(count) => {
                    self.bytes
                        .extend_from_slice(chunk.get(..count).unwrap_or_default());
                    if self.bytes.len() > self.limit {
                        return Progress::GaveUp(GaveUp::TooLarge);
                    }
                    budget = budget.saturating_sub(count);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Progress::GaveUp(GaveUp::Failed),
            }
        }
        if now >= self.deadline {
            return Progress::GaveUp(GaveUp::TimedOut);
        }
        Progress::Pending
    }
}

/// Writes `data` into a pipe as far as the pipe takes it, for as long as the deadline allows.
#[derive(Debug)]
pub(crate) struct Writer {
    data: Rc<str>,
    written: usize,
    deadline: Instant,
}

impl Writer {
    pub(crate) fn new(data: Rc<str>, now: Instant, timeout: Duration) -> Self {
        Self {
            data,
            written: 0,
            deadline: now + timeout,
        }
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Gives `sink`, a pipe that doesn't block, what it takes now. A reader that went away or
    /// didn't drain by the deadline made it give up.
    pub(crate) fn feed(&mut self, sink: &mut impl Write, now: Instant) -> Progress<()> {
        while let Some(rest) = self
            .data
            .as_bytes()
            .get(self.written..)
            .filter(|rest| !rest.is_empty())
        {
            match sink.write(rest) {
                Ok(0) => return Progress::GaveUp(GaveUp::Failed),
                Ok(count) => self.written += count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    return if now >= self.deadline {
                        Progress::GaveUp(GaveUp::TimedOut)
                    } else {
                        Progress::Pending
                    };
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return Progress::GaveUp(GaveUp::Failed),
            }
        }
        Progress::Done(())
    }
}

/// Makes reads and writes of `fd` return instead of waiting.
pub(crate) fn non_blocking(fd: &impl AsFd) -> io::Result<()> {
    let flags = fcntl_getfl(fd)?;
    fcntl_setfl(fd, flags | OFlags::NONBLOCK)?;
    Ok(())
}

/// What a read of a drop is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadKind {
    Text,
    Files,
}

/// A read that ended.
#[derive(Debug)]
pub(crate) struct Finished {
    pub(crate) generation: u64,
    pub(crate) kind: ReadKind,
    pub(crate) result: Result<Vec<u8>, GaveUp>,
}

enum Job {
    Write(Writer),
    Read {
        reader: Reader,
        generation: u64,
        kind: ReadKind,
    },
}

impl Job {
    fn deadline(&self) -> Instant {
        match self {
            Self::Write(writer) => writer.deadline(),
            Self::Read { reader, .. } => reader.deadline(),
        }
    }
}

/// A transfer that waits on the loop.
struct Live {
    id: u64,
    token: RegistrationToken,
    job: Job,
}

/// The transfers that wait for their pipe, registered with the event loop.
pub(crate) struct Transfers {
    handle: LoopHandle<'static, State>,
    live: Vec<Live>,
    next_id: u64,
}

impl Transfers {
    pub(crate) fn new(handle: LoopHandle<'static, State>) -> Self {
        Self {
            handle,
            live: Vec::new(),
            next_id: 0,
        }
    }

    /// Writes `data` into `fd`: at once if the pipe takes it, otherwise as the pipe drains. The
    /// pipe closes when the write is over, which is what tells the reader the text ended.
    pub(crate) fn write(&mut self, fd: OwnedFd, data: Rc<str>) {
        if non_blocking(&fd).is_err() {
            return;
        }
        let now = Instant::now();
        let mut file = File::from(fd);
        let mut writer = Writer::new(data, now, WRITE_TIMEOUT);
        match writer.feed(&mut file, now) {
            Progress::Done(()) => return,
            Progress::GaveUp(reason) => {
                tracing::debug!(reason = reason.reason(), "gave up writing a copy");
                return;
            }
            Progress::Pending => {}
        }
        let writing = self
            .live
            .iter()
            .filter(|live| matches!(live.job, Job::Write(_)))
            .count();
        if writing >= MAX_WRITES {
            tracing::debug!("gave up writing a copy: too many readers wait");
            tracing::info!(target: "atria_test", event = "too_many_readers");
            return;
        }
        self.register(file, Interest::WRITE, Job::Write(writer));
    }

    /// Reads `fd` until it ends, for at most `limit` bytes and `timeout`, as the pipe fills; the
    /// result comes as a [`Finished`] to the state. `false` when the pipe can't be read.
    pub(crate) fn read(
        &mut self,
        fd: OwnedFd,
        generation: u64,
        kind: ReadKind,
        timeout: Duration,
        limit: usize,
    ) -> bool {
        if non_blocking(&fd).is_err() {
            return false;
        }
        let job = Job::Read {
            reader: Reader::new(Instant::now(), timeout, limit),
            generation,
            kind,
        };
        self.register(File::from(fd), Interest::READ, job)
    }

    fn register(&mut self, file: File, interest: Interest, job: Job) -> bool {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let source = Generic::new(file, interest, Mode::Level);
        let token = self
            .handle
            .insert_source(source, move |_, file, state: &mut State| {
                let (action, finished) = state.transfers.ready(id, file);
                if let Some(finished) = finished {
                    state.read_finished(finished);
                }
                Ok(action)
            });
        match token {
            Ok(token) => {
                self.live.push(Live { id, token, job });
                true
            }
            Err(error) => {
                tracing::debug!(%error, "gave up a transfer: the loop took no pipe");
                false
            }
        }
    }

    /// The pipe of transfer `id` is ready for more.
    fn ready(&mut self, id: u64, mut file: &File) -> (PostAction, Option<Finished>) {
        let Some(index) = self.live.iter().position(|live| live.id == id) else {
            return (PostAction::Remove, None);
        };
        let now = Instant::now();
        let Some(live) = self.live.get_mut(index) else {
            return (PostAction::Remove, None);
        };
        let finished = match &mut live.job {
            Job::Write(writer) => match writer.feed(&mut file, now) {
                Progress::Pending => return (PostAction::Continue, None),
                Progress::Done(()) => None,
                Progress::GaveUp(reason) => {
                    tracing::debug!(reason = reason.reason(), "gave up writing a copy");
                    None
                }
            },
            Job::Read {
                reader,
                generation,
                kind,
            } => {
                let result = match reader.feed(&mut file, now) {
                    Progress::Pending => return (PostAction::Continue, None),
                    Progress::Done(bytes) => Ok(bytes),
                    Progress::GaveUp(reason) => Err(reason),
                };
                Some(Finished {
                    generation: *generation,
                    kind: *kind,
                    result,
                })
            }
        };
        self.live.swap_remove(index);
        (PostAction::Remove, finished)
    }

    /// Ends the reads of `generation`, closing their pipes; how many there were.
    pub(crate) fn cancel_reads(&mut self, generation: u64) -> usize {
        let handle = &self.handle;
        let before = self.live.len();
        self.live.retain(|live| {
            let ours =
                matches!(&live.job, Job::Read { generation: read, .. } if *read == generation);
            if ours {
                handle.remove(live.token);
            }
            !ours
        });
        before.saturating_sub(self.live.len())
    }

    /// How long until the nearest deadline, if a transfer waits.
    pub(crate) fn next_deadline_in(&self, now: Instant) -> Option<Duration> {
        self.live
            .iter()
            .map(|live| live.job.deadline().saturating_duration_since(now))
            .min()
    }

    /// Ends the transfers whose deadline passed, closing their pipes; the reads among them as
    /// results.
    pub(crate) fn expire(&mut self, now: Instant) -> Vec<Finished> {
        let mut expired = Vec::new();
        let handle = &self.handle;
        self.live.retain(|live| {
            if live.job.deadline() > now {
                return true;
            }
            handle.remove(live.token);
            match &live.job {
                Job::Write(_) => {
                    tracing::debug!(reason = GaveUp::TimedOut.reason(), "gave up writing a copy");
                }
                Job::Read {
                    generation, kind, ..
                } => expired.push(Finished {
                    generation: *generation,
                    kind: *kind,
                    result: Err(GaveUp::TimedOut),
                }),
            }
            false
        });
        expired
    }
}

#[cfg(test)]
mod tests {
    use std::io::pipe;

    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    /// A pipe that takes `room` bytes before it would block.
    struct Narrow {
        room: usize,
        taken: Vec<u8>,
    }

    impl Write for Narrow {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.room == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let count = buf.len().min(self.room);
            self.room -= count;
            self.taken
                .extend_from_slice(buf.get(..count).unwrap_or_default());
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A pipe that has `bytes` to read, then would block, or ends.
    struct Source {
        bytes: Vec<u8>,
        ends: bool,
    }

    impl Read for Source {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.bytes.is_empty() {
                return if self.ends {
                    Ok(0)
                } else {
                    Err(io::ErrorKind::WouldBlock.into())
                };
            }
            let count = buf.len().min(self.bytes.len());
            buf.get_mut(..count)
                .unwrap_or_default()
                .copy_from_slice(self.bytes.get(..count).unwrap_or_default());
            self.bytes.drain(..count);
            Ok(count)
        }
    }

    #[test]
    fn a_reader_is_pending_until_the_pipe_ends() {
        let now = Instant::now();
        let mut reader = Reader::new(now, SECOND, 100);
        let mut source = Source {
            bytes: b"he".to_vec(),
            ends: false,
        };
        assert_eq!(reader.feed(&mut source, now), Progress::Pending);
        source.bytes.extend_from_slice(b"llo");
        source.ends = true;
        assert_eq!(
            reader.feed(&mut source, now),
            Progress::Done(b"hello".to_vec())
        );
    }

    #[test]
    fn a_reader_over_its_limit_gives_up() {
        let now = Instant::now();
        let mut reader = Reader::new(now, SECOND, 99);
        let mut source = Source {
            bytes: vec![b'a'; 100],
            ends: true,
        };
        assert_eq!(
            reader.feed(&mut source, now),
            Progress::GaveUp(GaveUp::TooLarge)
        );
    }

    #[test]
    fn a_reader_past_its_deadline_gives_up_when_the_pipe_has_nothing() {
        let now = Instant::now();
        let mut reader = Reader::new(now, SECOND, 100);
        let mut source = Source {
            bytes: Vec::new(),
            ends: false,
        };
        assert_eq!(reader.feed(&mut source, now), Progress::Pending);
        assert_eq!(
            reader.feed(&mut source, now + SECOND),
            Progress::GaveUp(GaveUp::TimedOut)
        );
    }

    #[test]
    fn a_reader_takes_a_budget_a_call_from_a_source_that_floods() {
        let now = Instant::now();
        let mut reader = Reader::new(now, SECOND, 1 << 20);
        let mut source = Source {
            bytes: vec![b'a'; 1 << 19],
            ends: false,
        };
        assert_eq!(reader.feed(&mut source, now), Progress::Pending);
        assert_eq!(source.bytes.len(), (1 << 19) - READ_BUDGET);
    }

    #[test]
    fn a_writer_continues_where_the_pipe_stopped_taking() {
        let now = Instant::now();
        let mut writer = Writer::new(Rc::from("hello world"), now, SECOND);
        let mut sink = Narrow {
            room: 5,
            taken: Vec::new(),
        };
        assert_eq!(writer.feed(&mut sink, now), Progress::Pending);
        sink.room = 100;
        assert_eq!(writer.feed(&mut sink, now), Progress::Done(()));
        assert_eq!(sink.taken, b"hello world");
    }

    #[test]
    fn a_writer_whose_reader_does_not_drain_gives_up_at_the_deadline() {
        let now = Instant::now();
        let mut writer = Writer::new(Rc::from("hello"), now, SECOND);
        let mut sink = Narrow {
            room: 0,
            taken: Vec::new(),
        };
        assert_eq!(writer.feed(&mut sink, now), Progress::Pending);
        assert_eq!(
            writer.feed(&mut sink, now + SECOND),
            Progress::GaveUp(GaveUp::TimedOut)
        );
    }

    #[test]
    fn a_writer_whose_reader_went_away_gives_up() {
        let (reader, writer_end) = pipe().unwrap();
        drop(reader);
        let now = Instant::now();
        let mut writer = Writer::new(Rc::from("hello"), now, SECOND);
        let mut file = File::from(OwnedFd::from(writer_end));
        assert_eq!(
            writer.feed(&mut file, now),
            Progress::GaveUp(GaveUp::Failed)
        );
    }

    #[test]
    fn a_real_pipe_takes_a_copy_in_parts_for_a_reader_that_drains_slowly() {
        let (reader, writer_end) = pipe().unwrap();
        let fd = OwnedFd::from(writer_end);
        non_blocking(&fd).unwrap();
        let mut file = File::from(fd);
        let text: Rc<str> = Rc::from("a".repeat(300_000));
        let now = Instant::now();
        let mut writer = Writer::new(Rc::clone(&text), now, SECOND);
        assert_eq!(writer.feed(&mut file, now), Progress::Pending);
        let mut reader = File::from(OwnedFd::from(reader));
        let mut seen = 0;
        let mut chunk = [0_u8; 4096];
        let mut progress = writer.feed(&mut file, now);
        while progress == Progress::Pending {
            seen += reader.read(&mut chunk).unwrap();
            progress = writer.feed(&mut file, now);
        }
        assert_eq!(progress, Progress::Done(()));
        // the pipe closes with the writer's file
        drop(file);
        loop {
            let count = reader.read(&mut chunk).unwrap();
            if count == 0 {
                break;
            }
            seen += count;
        }
        assert_eq!(seen, text.len());
    }
}
