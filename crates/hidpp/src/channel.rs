use crate::{Error, Report, Result};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::Duration;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);

/// Big enough for any hidraw frame we care about; longer ones are not HID++ we decode.
const READ_BUF_LEN: usize = 64;
const ERROR_SUB_ID_2_0: u8 = 0xFF;
const ERROR_SUB_ID_1_0: u8 = 0x8F;
/// Index of a direct (USB/Bluetooth) device in a request.
const DIRECT_INDEX: u8 = 0xFF;
/// Index Bluetooth direct devices may answer with instead.
const BT_REPLY_INDEX: u8 = 0x00;

/// HID++ 1.0 long register read of the receiver info register (pairing info and names).
const GET_LONG_REGISTER: u8 = 0x83;
const REG_RECEIVER_INFO: u8 = 0xB5;

type Pending = (Report, mpsc::Sender<Result<Report>>);

#[derive(Default)]
struct Shared {
    pending: Mutex<Option<Pending>>,
    subscribers: Mutex<Vec<mpsc::Sender<Report>>>,
    disconnected: AtomicBool,
}

/// One HID++ link: a reader thread plus a serialized request/response writer.
pub struct Channel {
    /// Held for the whole of a request, so only one is in flight.
    writer: Mutex<Box<dyn Write + Send>>,
    shared: Arc<Shared>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `Some` when `r` answers `q` (successfully or with a protocol error).
/// The Bluetooth index-0 reply rule follows Solaar base.py `ping` (GPL-2.0-or-later).
fn classify(q: &Report, r: &Report) -> Option<Result<Report>> {
    let bt_reply = q.device == DIRECT_INDEX && r.device == BT_REPLY_INDEX;
    if r.device != q.device && !bt_reply {
        return None;
    }
    let echoes_request = r.address == q.sub_id && r.params[0] == q.address;
    if r.sub_id == q.sub_id && r.address == q.address {
        // Every slot's info and name read is `83 B5`: the selector tells them apart,
        // as in Solaar base.py; another selector's answer is not ours.
        if q.sub_id == GET_LONG_REGISTER
            && q.address == REG_RECEIVER_INFO
            && r.params[0] != q.params[0]
        {
            return None;
        }
        Some(Ok(*r))
    } else if r.sub_id == ERROR_SUB_ID_2_0 && echoes_request {
        Some(Err(Error::Feature { code: r.params[1] }))
    } else if r.sub_id == ERROR_SUB_ID_1_0 && echoes_request {
        Some(Err(Error::Register { code: r.params[1] }))
    } else {
        None
    }
}

impl Shared {
    fn dispatch(&self, report: Report) {
        let mut pending = lock(&self.pending);
        if let Some((q, tx)) = pending.as_ref()
            && let Some(result) = classify(q, &report)
        {
            // The requester may have timed out and dropped the receiver.
            let _ = tx.send(result);
            *pending = None;
            return;
        }
        drop(pending);
        lock(&self.subscribers).retain(|s| s.send(report).is_ok());
    }

    /// Fail the pending request and refuse new ones.
    fn disconnect(&self) {
        let mut pending = lock(&self.pending);
        self.disconnected.store(true, Ordering::SeqCst);
        if let Some((_, tx)) = pending.take() {
            let _ = tx.send(Err(Error::Disconnected));
        }
        lock(&self.subscribers).clear();
    }
}

fn read_loop(mut reader: impl Read, shared: &Shared) {
    let mut buf = [0u8; READ_BUF_LEN];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                // Other HID reports share the node: not ours, drop them.
                if let Ok(report) = Report::decode(&buf[..n]) {
                    shared.dispatch(report);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    shared.disconnect();
}

impl Channel {
    pub fn new(reader: impl Read + Send + 'static, writer: impl Write + Send + 'static) -> Channel {
        let shared = Arc::new(Shared::default());
        let reader_shared = shared.clone();
        // shortcut: the reader thread blocks in read() and cannot be stopped when the Channel drops; it exits only on EOF/error. Fine for hidractl and hidrad: the daemon drops a Channel only after its worker has seen the reader exit, so nothing leaks. Upgrade if a Channel must be dropped while its node is still open.
        thread::spawn(move || read_loop(reader, &reader_shared));
        Channel {
            writer: Mutex::new(Box::new(writer)),
            shared,
        }
    }

    fn write_report(writer: &mut dyn Write, req: &Report) -> Result<()> {
        writer.write_all(&req.encode())?;
        writer.flush()?;
        Ok(())
    }

    /// Fire and forget (e.g. setCurrentHost, after which the device may not answer).
    pub fn send(&self, req: Report) -> Result<()> {
        let mut writer = lock(&self.writer);
        if self.shared.disconnected.load(Ordering::SeqCst) {
            return Err(Error::Disconnected);
        }
        Self::write_report(&mut **writer, &req)
    }

    pub fn request(&self, req: Report, timeout: Duration) -> Result<Report> {
        let mut writer = lock(&self.writer);
        let (tx, rx) = mpsc::channel();
        {
            let mut pending = lock(&self.shared.pending);
            if self.shared.disconnected.load(Ordering::SeqCst) {
                return Err(Error::Disconnected);
            }
            *pending = Some((req, tx));
        }
        let outcome = Self::write_report(&mut **writer, &req).and_then(|()| {
            rx.recv_timeout(timeout).map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => Error::Timeout,
                mpsc::RecvTimeoutError::Disconnected => Error::Disconnected,
            })?
        });
        if outcome.is_err() {
            *lock(&self.shared.pending) = None;
            // The answer may have landed between the timeout and clearing the slot.
            if let Ok(late) = rx.try_recv() {
                return late;
            }
        }
        outcome
    }

    /// Every report that was not the response to a request.
    pub fn subscribe(&self) -> mpsc::Receiver<Report> {
        let (tx, rx) = mpsc::channel();
        let mut subscribers = lock(&self.shared.subscribers);
        // After a disconnect nothing clears the list again: drop the sender so `recv` fails.
        if !self.shared.disconnected.load(Ordering::SeqCst) {
            subscribers.push(tx);
        }
        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::trace::MockLink;
    use std::io;

    const SW: u8 = 0x0B;
    const REQ: &str = "> 11 01 0D 2B 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00";

    fn long_req() -> Report {
        Report::new_long(1, 0x0D, 0x20 | SW, &[0])
    }

    #[test]
    fn matches_response() {
        let (r, w) = MockLink::from_trace(&format!(
            "{REQ}\n< 11 01 0D 2B 00 05 DC 03 E8 00 00 00 00 00 00 00 00 00 00 00"
        ));
        let ch = Channel::new(r, w);
        let resp = ch.request(long_req(), DEFAULT_TIMEOUT).unwrap();
        assert_eq!(&resp.params[..5], &[0x00, 0x05, 0xDC, 0x03, 0xE8]);
    }

    #[test]
    fn foreign_response_is_not_matched() {
        // same feature+function but another program's sw_id (0x01) arrives first, then ours
        let t = format!(
            "{REQ}\n< 11 01 0D 21 00 01 F4 03 E8 00 00 00 00 00 00 00 00 00 00 00\n< 11 01 0D 2B 00 05 DC 03 E8 00 00 00 00 00 00 00 00 00 00 00"
        );
        let (r, w) = MockLink::from_trace(&t);
        let ch = Channel::new(r, w);
        let sub = ch.subscribe();
        let resp = ch.request(long_req(), DEFAULT_TIMEOUT).unwrap();
        assert_eq!(resp.params[2], 0xDC);
        assert_eq!(
            sub.recv_timeout(Duration::from_millis(200))
                .unwrap()
                .address,
            0x21
        );
    }

    #[test]
    fn feature_error_maps() {
        let (r, w) = MockLink::from_trace(&format!(
            "{REQ}\n< 11 01 FF 0D 2B 02 00 00 00 00 00 00 00 00 00 00 00 00 00 00"
        ));
        let err = Channel::new(r, w)
            .request(long_req(), DEFAULT_TIMEOUT)
            .unwrap_err();
        assert!(matches!(err, Error::Feature { code: 0x02 }));
    }

    #[test]
    fn register_error_maps() {
        let (r, w) = MockLink::from_trace(
            "> 11 01 00 1B 00 00 5A 00 00 00 00 00 00 00 00 00 00 00 00 00\n< 10 01 8F 00 1B 09 00",
        );
        let req = Report::new_long(1, 0x00, 0x1B, &[0x00, 0x00, 0x5A]);
        let err = Channel::new(r, w)
            .request(req, DEFAULT_TIMEOUT)
            .unwrap_err();
        assert!(matches!(err, Error::Register { code: 0x09 }));
    }

    #[test]
    fn reader_eof_fails_pending_request() {
        let (r, w) = MockLink::from_trace(REQ);
        let err = Channel::new(r, w)
            .request(long_req(), DEFAULT_TIMEOUT)
            .unwrap_err();
        assert!(matches!(err, Error::Disconnected));
    }

    #[test]
    fn bt_device_answering_index_zero_is_matched() {
        let (r, w) = MockLink::from_trace(
            "> 11 FF 0D 2B 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00\n< 11 00 0D 2B 00 05 DC 03 E8 00 00 00 00 00 00 00 00 00 00 00",
        );
        let req = Report::new_long(0xFF, 0x0D, 0x2B, &[0]);
        let resp = Channel::new(r, w).request(req, DEFAULT_TIMEOUT).unwrap();
        assert_eq!(resp.params[2], 0xDC);
    }

    /// A reader that never produces data.
    struct Silent;
    impl Read for Silent {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }
    }

    #[test]
    fn timeout_when_no_answer() {
        let ch = Channel::new(Silent, io::sink());
        let err = ch
            .request(long_req(), Duration::from_millis(100))
            .unwrap_err();
        assert!(matches!(err, Error::Timeout));
    }

    #[test]
    fn requests_after_disconnect_fail_without_writing() {
        // The script holds one step; a second write would panic the mock.
        let (r, w) = MockLink::from_trace(REQ);
        let ch = Channel::new(r, w);
        assert!(matches!(
            ch.request(long_req(), DEFAULT_TIMEOUT),
            Err(Error::Disconnected)
        ));
        assert!(matches!(ch.send(long_req()), Err(Error::Disconnected)));
        assert!(matches!(
            ch.request(long_req(), DEFAULT_TIMEOUT),
            Err(Error::Disconnected)
        ));
    }

    #[test]
    fn malformed_frame_is_dropped() {
        let (r, w) = MockLink::from_trace(&format!(
            "{REQ}\n< 11 01 0D\n< 11 01 0D 2B 00 05 DC 03 E8 00 00 00 00 00 00 00 00 00 00 00"
        ));
        let resp = Channel::new(r, w)
            .request(long_req(), DEFAULT_TIMEOUT)
            .unwrap();
        assert_eq!(resp.params[2], 0xDC);
    }

    #[test]
    fn subscribe_after_disconnect_is_closed() {
        let (r, w) = MockLink::from_trace(REQ);
        let ch = Channel::new(r, w);
        // The reader hits EOF while this request is pending.
        assert!(ch.request(long_req(), DEFAULT_TIMEOUT).is_err());
        let sub = ch.subscribe();
        assert!(matches!(
            sub.recv_timeout(Duration::from_millis(500)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }
}
