//! Trace files: one frame per line, `> ` (host to device) or `< ` (device to
//! host) followed by space-separated hex. `#` comments and blank lines are
//! ignored. `MockLink` replays a trace as a fake device; `TraceWriter` records
//! one from a real link.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex, PoisonError};

const HOST_TO_DEVICE: &str = ">";
const DEVICE_TO_HOST: &str = "<";

fn hex_line(dir: &str, frame: &[u8]) -> String {
    let mut line = dir.to_string();
    for b in frame {
        write!(line, " {b:02X}").expect("writing to a String cannot fail");
    }
    line.push('\n');
    line
}

/// Records everything that crosses a link into a trace file.
#[derive(Clone)]
pub struct TraceWriter {
    file: Arc<Mutex<File>>,
}

impl TraceWriter {
    pub fn new(file: File) -> TraceWriter {
        TraceWriter {
            file: Arc::new(Mutex::new(file)),
        }
    }

    /// Wrap both halves of a link so their frames land in the same file.
    pub fn wrap<R: Read, W: Write>(
        self,
        reader: R,
        writer: W,
    ) -> (TracedReader<R>, TracedWriter<W>) {
        (
            TracedReader {
                inner: reader,
                trace: self.clone(),
            },
            TracedWriter {
                inner: writer,
                trace: self,
            },
        )
    }

    fn record(&self, dir: &str, frame: &[u8]) -> io::Result<()> {
        let mut f = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        f.write_all(hex_line(dir, frame).as_bytes())?;
        f.flush()
    }
}

pub struct TracedReader<R> {
    inner: R,
    trace: TraceWriter,
}

impl<R: Read> Read for TracedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.trace.record(DEVICE_TO_HOST, &buf[..n])?;
        }
        Ok(n)
    }
}

pub struct TracedWriter<W> {
    inner: W,
    trace: TraceWriter,
}

impl<W: Write> Write for TracedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Record first: the reply can be read and recorded before write() returns.
        self.trace.record(HOST_TO_DEVICE, buf)?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(any(test, feature = "mock"))]
pub use mock::{MockLink, MockReader, MockWriter};

#[cfg(any(test, feature = "mock"))]
mod mock {
    use super::{DEVICE_TO_HOST, HOST_TO_DEVICE};
    use std::collections::VecDeque;
    use std::io::{self, Read, Write};
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

    /// An expected host write and the device frames it triggers.
    struct Step {
        expect: Vec<u8>,
        replies: Vec<Vec<u8>>,
    }

    #[derive(Default)]
    struct State {
        /// Frames ready for the reader.
        queue: VecDeque<Vec<u8>>,
        script: VecDeque<Step>,
        /// The writer was dropped: no more frames will ever be queued.
        closed: bool,
    }

    type Shared = Arc<(Mutex<State>, Condvar)>;

    fn lock(shared: &Shared) -> MutexGuard<'_, State> {
        shared.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn parse_hex(s: &str) -> Vec<u8> {
        s.split_whitespace()
            .map(|b| {
                u8::from_str_radix(b, 16).unwrap_or_else(|_| panic!("bad hex byte {b:?} in trace"))
            })
            .collect()
    }

    fn to_hex(frame: &[u8]) -> String {
        frame
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub struct MockLink;

    impl MockLink {
        /// Panics on a malformed trace (it is test input).
        pub fn from_trace(text: &str) -> (MockReader, MockWriter) {
            let mut state = State::default();
            for raw in text.lines() {
                let line = raw.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some(rest) = line.strip_prefix(HOST_TO_DEVICE) {
                    state.script.push_back(Step {
                        expect: parse_hex(rest),
                        replies: Vec::new(),
                    });
                } else if let Some(rest) = line.strip_prefix(DEVICE_TO_HOST) {
                    let frame = parse_hex(rest);
                    match state.script.back_mut() {
                        Some(step) => step.replies.push(frame),
                        None => state.queue.push_back(frame),
                    }
                } else {
                    panic!("trace line must start with '>' or '<': {line:?}");
                }
            }
            let shared: Shared = Arc::new((Mutex::new(state), Condvar::new()));
            (MockReader(shared.clone()), MockWriter(shared))
        }
    }

    pub struct MockReader(Shared);

    impl Read for MockReader {
        /// Blocks while a write could still queue more frames; `Ok(0)` is EOF.
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut state = lock(&self.0);
            loop {
                if let Some(frame) = state.queue.pop_front() {
                    assert!(buf.len() >= frame.len(), "read buffer smaller than a frame");
                    buf[..frame.len()].copy_from_slice(&frame);
                    return Ok(frame.len());
                }
                if state.script.is_empty() || state.closed {
                    return Ok(0);
                }
                state = self.0.1.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        }
    }

    pub struct MockWriter(Shared);

    impl Write for MockWriter {
        /// Panics (in the caller's thread) if the bytes differ from the script.
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut state = lock(&self.0);
            let step = state.script.pop_front();
            match step {
                Some(step) if step.expect == buf => {
                    state.queue.extend(step.replies);
                    self.0.1.notify_all();
                    Ok(buf.len())
                }
                other => {
                    drop(state); // do not poison the mutex the reader thread uses
                    let want = other.map_or("<end of script>".to_string(), |s| to_hex(&s.expect));
                    panic!(
                        "unexpected write\n  wrote:    {}\n  expected: {want}",
                        to_hex(buf)
                    );
                }
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Drop for MockWriter {
        fn drop(&mut self) {
            lock(&self.0).closed = true;
            self.0.1.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn mock_ignores_comments_and_accepts_lowercase_hex() {
        let (mut r, mut w) =
            MockLink::from_trace("# boot\n\n< 10 01 41 00 0a 00 00\n> 10 01 81 00 aa 00 00\n");
        let mut buf = [0u8; 64];
        assert_eq!(r.read(&mut buf).unwrap(), 7);
        assert_eq!(&buf[..7], &[0x10, 0x01, 0x41, 0x00, 0x0A, 0, 0]);
        w.write_all(&[0x10, 0x01, 0x81, 0x00, 0xAA, 0, 0]).unwrap();
        assert_eq!(r.read(&mut buf).unwrap(), 0);
    }

    #[test]
    #[should_panic(expected = "unexpected write")]
    fn mock_panics_on_mismatch() {
        let (_r, mut w) = MockLink::from_trace("> 10 01 81 00 AA 00 00");
        let _ = w.write(&[0x10, 0x01, 0x81, 0x00, 0xBB, 0, 0]);
    }

    #[test]
    fn recorded_trace_replays() {
        let path = std::env::temp_dir().join(format!("hidpp-trace-{}.txt", std::process::id()));
        let (r, w) = MockLink::from_trace("> 10 01 81 00 AA 00 00\n< 10 01 81 00 AA 05 00");
        let (mut tr, mut tw) = TraceWriter::new(File::create(&path).unwrap()).wrap(r, w);
        tw.write_all(&[0x10, 0x01, 0x81, 0x00, 0xAA, 0, 0]).unwrap();
        let mut buf = [0u8; 64];
        let n = tr.read(&mut buf).unwrap();
        assert_eq!(n, 7);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(text, "> 10 01 81 00 AA 00 00\n< 10 01 81 00 AA 05 00\n");
    }

    #[test]
    fn request_is_recorded_before_it_reaches_the_device() {
        struct Peek(std::path::PathBuf, Vec<String>);
        impl Write for Peek {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.1.push(std::fs::read_to_string(&self.0)?);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let path = std::env::temp_dir().join(format!("hidpp-order-{}.txt", std::process::id()));
        let mut tw = TraceWriter::new(File::create(&path).unwrap())
            .wrap(io::empty(), Peek(path.clone(), Vec::new()))
            .1;
        tw.write_all(&[0x10, 0x01]).unwrap();
        let seen = tw.inner.1.clone();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(seen, ["> 10 01\n"]);
    }
}
