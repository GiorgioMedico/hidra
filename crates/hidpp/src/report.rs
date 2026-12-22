use crate::{Error, Result};

pub const SHORT_ID: u8 = 0x10;
pub const LONG_ID: u8 = 0x11;
pub const SHORT_LEN: usize = 7;
pub const LONG_LEN: usize = 20;
const PARAMS_LEN: usize = 16;
const SHORT_PARAMS_LEN: usize = SHORT_LEN - 4;

/// One HID++ report. HID++ 2.0 view: `sub_id` is the feature index and
/// `address` is `function << 4 | sw_id`.
// shortcut: no 0x12 (very long) reports, add when a device needs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub long: bool,
    pub device: u8,
    pub sub_id: u8,
    pub address: u8,
    pub params: [u8; PARAMS_LEN],
}

impl Report {
    /// Panics if `params` is longer than 16 bytes (programming error).
    pub fn new_long(device: u8, sub_id: u8, address: u8, params: &[u8]) -> Report {
        assert!(
            params.len() <= PARAMS_LEN,
            "HID++ long report takes at most 16 parameter bytes"
        );
        let mut p = [0; PARAMS_LEN];
        p[..params.len()].copy_from_slice(params);
        Report {
            long: true,
            device,
            sub_id,
            address,
            params: p,
        }
    }

    /// Panics if `params` is longer than 3 bytes (programming error).
    pub fn new_short(device: u8, sub_id: u8, address: u8, params: &[u8]) -> Report {
        assert!(
            params.len() <= SHORT_PARAMS_LEN,
            "HID++ short report takes at most 3 parameter bytes"
        );
        Report {
            long: false,
            ..Report::new_long(device, sub_id, address, params)
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let (id, n) = if self.long {
            (LONG_ID, PARAMS_LEN)
        } else {
            (SHORT_ID, SHORT_PARAMS_LEN)
        };
        let mut out = vec![id, self.device, self.sub_id, self.address];
        out.extend_from_slice(&self.params[..n]);
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Report> {
        let (long, len) = match buf.first() {
            Some(&SHORT_ID) => (false, SHORT_LEN),
            Some(&LONG_ID) => (true, LONG_LEN),
            other => return Err(Error::Malformed(format!("unknown report id {other:02x?}"))),
        };
        if buf.len() != len {
            return Err(Error::Malformed(format!(
                "report length {} != {len}",
                buf.len()
            )));
        }
        let mut params = [0; PARAMS_LEN];
        params[..len - 4].copy_from_slice(&buf[4..]);
        Ok(Report {
            long,
            device: buf[1],
            sub_id: buf[2],
            address: buf[3],
            params,
        })
    }

    pub fn function(&self) -> u8 {
        self.address >> 4
    }

    pub fn sw_id(&self) -> u8 {
        self.address & 0x0F
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    #[test]
    fn long_roundtrip() {
        let r = Report::new_long(0x01, 0x0D, 0x2B, &[0x00]);
        let b = r.encode();
        assert_eq!(b.len(), 20);
        assert_eq!(&b[..5], &[0x11, 0x01, 0x0D, 0x2B, 0x00]);
        assert_eq!(Report::decode(&b).unwrap(), r);
        assert_eq!((r.function(), r.sw_id()), (2, 0x0B));
    }

    #[test]
    fn short_decodes_with_zero_padding() {
        let r = Report::decode(&[0x10, 0x01, 0x8F, 0x00, 0x1B, 0x09, 0x00]).unwrap();
        assert!(!r.long);
        assert_eq!(
            (r.sub_id, r.address, r.params[0], r.params[1], r.params[3]),
            (0x8F, 0x00, 0x1B, 0x09, 0)
        );
    }

    #[test]
    fn rejects_unknown_id_and_bad_length() {
        assert!(matches!(
            Report::decode(&[0x20, 1, 2, 3, 4, 5, 6]),
            Err(Error::Malformed(_))
        ));
        assert!(matches!(
            Report::decode(&[0x11, 1, 2]),
            Err(Error::Malformed(_))
        ));
    }
}
