//! VAXEE feature-report codec: `[0E | A5 cmd kind len data…]`.
//!
//! See `docs/protocols/vaxee.md`.

use agnoperiph_core::{CoreError, CoreResult, PollingRateHz};
use agnoperiph_transport::{FixedReportValidator, ReportKind};

pub const VAXEE_VID: u16 = 0x3057;
pub const USAGE_PAGE: u16 = 0xFF05;
pub const USAGE_ID: u16 = 0x0001;
pub const REPORT_ID: u8 = 0x0E;
/// Report id plus 63 data bytes.
pub const REPORT_LEN: usize = 64;

pub const DPI_STAGE_COUNT: u8 = 4;
pub const DPI_MIN: u32 = 100;
pub const DPI_MAX: u32 = 26_000;
pub const DPI_STEP: u32 = 50;
/// Debounce times by wire index minus one. The order is the vendor's.
pub const DEBOUNCE_MS: [u8; 5] = [2, 3, 4, 8, 0];

const MAGIC: u8 = 0xA5;
const HEADER_LEN: usize = 5;

pub mod kind {
    pub const READ: u8 = 0x01;
    pub const WRITE: u8 = 0x02;
    pub const WRITE_ACK: u8 = 0x03;
}

pub mod cmd {
    pub const FIRMWARE: u8 = 0x01;
    pub const ACTIVE_STAGE: u8 = 0x02;
    pub const DPI_VALUE: u8 = 0x04;
    pub const DEBOUNCE: u8 = 0x05;
    pub const POLLING_RATE: u8 = 0x07;
    pub const TRACKING: u8 = 0x08;
    pub const LIFT_OFF: u8 = 0x09;
    pub const MOUSE_PID: u8 = 0x0A;
    pub const BATTERY: u8 = 0x0B;
    pub const CHARGING: u8 = 0x10;

    pub const WRITABLE: &[u8] = &[
        ACTIVE_STAGE,
        DPI_VALUE,
        DEBOUNCE,
        POLLING_RATE,
        TRACKING,
        LIFT_OFF,
    ];
}

/// Interfaces by product id. The first five are receivers.
pub const RECEIVER_PIDS: &[u16] = &[0x0005, 0x1001, 0x1002, 0x2001, 0x2002];
pub const MICE: &[(u16, &str)] = &[
    (0x1003, "VAXEE XE Wireless"),
    (0x1004, "VAXEE NP-01S Wireless"),
    (0x1005, "VAXEE AX Wireless"),
    (0x1006, "VAXEE NP-01 Wireless"),
    (0x1007, "VAXEE XE-S Wireless"),
    (0x1008, "VAXEE XE-S-L Wireless"),
    (0x1009, "VAXEE x Ninjutso Sora"),
    (0x1010, "VAXEE E1 Wireless"),
    (0x1011, "VAXEE NP-01S V2 Wireless"),
    (0x1012, "VAXEE XE V2 Wireless"),
    (0x1013, "VAXEE NP-01S Ergo Wireless"),
    (0x1014, "VAXEE NP-01S V3 Wireless"),
    (0x1015, "VAXEE NP-01 Ergo Wireless"),
];
/// Receivers that carry rates above 1000 Hz.
pub const HIGH_RATE_PIDS: &[u16] = &[0x1002, 0x2001, 0x2002];
/// Interfaces whose tracking setting is `[mode, motion_sync]` instead of one combined byte.
pub const TWO_BYTE_TRACKING_PIDS: &[u16] = &[0x2002, 0x1014, 0x1015];

pub fn encode_request(command: u8, kind: u8, len: u8, data: &[u8]) -> CoreResult<[u8; REPORT_LEN]> {
    if data.len() > usize::from(len) || usize::from(len) > REPORT_LEN - HEADER_LEN {
        return Err(CoreError::Validation("VAXEE payload too long".to_owned()));
    }
    let mut report = [0u8; REPORT_LEN];
    report[..HEADER_LEN].copy_from_slice(&[REPORT_ID, MAGIC, command, kind, len]);
    report[HEADER_LEN..HEADER_LEN + data.len()].copy_from_slice(data);
    Ok(report)
}

/// Returns the data of a read reply, or an empty slice for a write acknowledgement.
///
/// `None` means that the report answers something else, for example the previous request.
pub fn decode_reply(raw: &[u8], command: u8, expected_kind: u8) -> Option<&[u8]> {
    let [REPORT_ID, MAGIC, cmd, reply_kind, len, data @ ..] = raw else {
        return None;
    };
    if *cmd != command || *reply_kind != expected_kind {
        return None;
    }
    if expected_kind == kind::WRITE_ACK {
        return Some(&[]);
    }
    data.get(..usize::from(*len))
}

pub fn validator() -> FixedReportValidator {
    FixedReportValidator::new(vec![REPORT_LEN], vec![REPORT_ID]).with_checksum(verify_outgoing)
}

fn verify_outgoing(report_kind: ReportKind, report: &[u8]) -> Result<(), String> {
    if report_kind != ReportKind::Feature || report[1] != MAGIC {
        return Err("VAXEE requires feature reports that start with 0xA5".to_owned());
    }
    match report[3] {
        kind::READ => Ok(()),
        kind::WRITE if cmd::WRITABLE.contains(&report[2]) => Ok(()),
        _ => Err(format!("blocked VAXEE write 0x{:02X}", report[2])),
    }
}

const POLLING_CODES: [(PollingRateHz, u8); 5] = [
    (PollingRateHz::Hz500, 1),
    (PollingRateHz::Hz1000, 2),
    (PollingRateHz::Hz2000, 3),
    (PollingRateHz::Hz4000, 4),
    (PollingRateHz::Hz8000, 5),
];

pub fn encode_polling_rate(rate: PollingRateHz) -> CoreResult<u8> {
    POLLING_CODES
        .iter()
        .find(|(known, _)| *known == rate)
        .map(|(_, code)| *code)
        .ok_or(CoreError::UnsupportedCapability("polling_rate"))
}

pub fn decode_polling_rate(code: u8) -> CoreResult<PollingRateHz> {
    POLLING_CODES
        .iter()
        .find(|(_, known)| *known == code)
        .map(|(rate, _)| *rate)
        .ok_or_else(|| CoreError::Protocol(format!("unknown VAXEE polling code {code}")))
}

/// Tracking mode of single-byte firmware: competitive (1, 3) or standard (2, 4), and Motion Sync
/// off (1, 2) or on (3, 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tracking {
    pub is_competitive: bool,
    pub has_motion_sync: bool,
}

impl Tracking {
    pub fn decode(data: &[u8]) -> CoreResult<Self> {
        match *data {
            [mode @ 0..=1, motion @ 0..=1] => Ok(Self {
                is_competitive: mode == 1,
                has_motion_sync: motion == 1,
            }),
            [combined @ 1..=4] => Ok(Self {
                is_competitive: combined % 2 == 1,
                has_motion_sync: combined > 2,
            }),
            _ => Err(CoreError::Protocol(format!(
                "unknown VAXEE tracking mode {data:02X?}"
            ))),
        }
    }

    pub fn encode(self, len: u8) -> Vec<u8> {
        if len == 2 {
            vec![
                u8::from(self.is_competitive),
                u8::from(self.has_motion_sync),
            ]
        } else {
            vec![if self.is_competitive { 1 } else { 2 } + 2 * u8::from(self.has_motion_sync)]
        }
    }
}
