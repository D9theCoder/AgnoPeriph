//! XVI page/command codec: 64-byte feature reports without a report id.
//!
//! See `docs/protocols/xvi-page-command.md`. The WLmouse driver builds its frames with
//! [`encode_frame`].

use agnoperiph_core::{
    BatteryStatus, ChargingState, CoreError, CoreResult, DpiStage, DpiValue, PollingRateHz,
};
use agnoperiph_transport::{FixedReportValidator, ReportKind};

pub const PACKET_LEN: usize = 64;
/// `hidapi` needs the report id (`0x00`) in front of the packet.
pub const BUFFER_LEN: usize = PACKET_LEN + 1;
pub const HEADER_LEN: usize = 6;

pub mod status {
    pub const ASLEEP: u8 = 0x02;
    pub const PENDING: u8 = 0xA0;
    pub const OK: u8 = 0xA1;
    pub const UNSUPPORTED: u8 = 0xA2;
    pub const BUSY: u8 = 0xA3;
    /// Glorious receivers send this instead of [`ASLEEP`].
    pub const OFFLINE: u8 = 0xA4;
}

pub mod page {
    pub const DEVICE: u8 = 0x00;
    pub const PROFILE: u8 = 0x01;
    pub const BUTTONS: u8 = 0x03;
}

/// Write commands. The matching read command has the top bit set.
pub mod cmd {
    pub const READ: u8 = 0x80;

    pub const FIRMWARE: u8 = 0x81;
    pub const BATTERY: u8 = 0x83;
    pub const ACTIVE_PROFILE: u8 = 0x85;
    /// [`SLEEP`] and [`DEBOUNCE`] are on [`super::page::DEVICE`], [`BUTTON`] is on
    /// [`super::page::BUTTONS`], and the other settings are on [`super::page::PROFILE`].
    pub const SLEEP: u8 = 0x07;
    pub const DEBOUNCE: u8 = 0x08;

    pub const POLLING_RATE: u8 = 0x00;
    pub const DPI_STAGES: u8 = 0x01;
    pub const ACTIVE_STAGE: u8 = 0x02;
    pub const ANGLE_SNAPPING: u8 = 0x04;
    pub const LIFT_OFF: u8 = 0x08;
    pub const MOTION_SYNC: u8 = 0x09;
    pub const RIPPLE_CONTROL: u8 = 0x0A;
    pub const ANGLE_TUNING: u8 = 0x14;

    pub const BUTTON: u8 = 0x00;
}

/// Commands of the older G-Wolves frame `[0, length, cmd, is_wireless, data…]`.
pub mod short_cmd {
    pub const POLLING_RATE: u8 = 0x02;
    pub const DEBOUNCE: u8 = 0x05;
    pub const LIFT_OFF: u8 = 0x06;
    pub const ANGLE_SNAPPING: u8 = 0x07;
    pub const MOTION_SYNC: u8 = 0x11;
    pub const BATTERY: u8 = 0x8F;
}

const PAGE_WRITES: &[(u8, u8)] = &[
    (page::DEVICE, cmd::SLEEP),
    (page::DEVICE, cmd::DEBOUNCE),
    (page::PROFILE, cmd::POLLING_RATE),
    (page::PROFILE, cmd::DPI_STAGES),
    (page::PROFILE, cmd::ACTIVE_STAGE),
    (page::PROFILE, cmd::ANGLE_SNAPPING),
    (page::PROFILE, cmd::LIFT_OFF),
    (page::PROFILE, cmd::MOTION_SYNC),
    (page::PROFILE, cmd::RIPPLE_CONTROL),
    (page::PROFILE, cmd::ANGLE_TUNING),
    (page::BUTTONS, cmd::BUTTON),
];

pub const MAX_ANGLE_DEG: i8 = 30;
/// Stored value for "never sleep". The firmware also uses `0` and `0xFF00` for it.
const SLEEP_NEVER: u16 = 0xFFFF;

/// Arguments that write the sleep timer. `0` seconds means never.
pub const fn encode_sleep(profile: u8, seconds: u16) -> [u8; 3] {
    let stored = if seconds == 0 { SLEEP_NEVER } else { seconds };
    let [high, low] = stored.to_be_bytes();
    [profile, high, low]
}

/// Decodes `[profile, seconds_hi, seconds_lo]`.
pub fn decode_sleep(data: &[u8]) -> Option<u16> {
    let seconds = u16::from_be_bytes([*data.get(1)?, *data.get(2)?]);
    Some(if seconds >= 0xFF00 { 0 } else { seconds })
}

const SHORT_WRITES: &[u8] = &[
    short_cmd::POLLING_RATE,
    short_cmd::DEBOUNCE,
    short_cmd::LIFT_OFF,
    short_cmd::ANGLE_SNAPPING,
    short_cmd::MOTION_SYNC,
];

fn too_long() -> CoreError {
    CoreError::Validation(format!(
        "XVI arguments exceed {} bytes",
        PACKET_LEN - HEADER_LEN
    ))
}

/// Builds `[00 | 00 00 target length page cmd args…]`.
pub fn encode_frame(
    target: u8,
    length: u8,
    page: u8,
    command: u8,
    args: &[u8],
) -> CoreResult<[u8; BUFFER_LEN]> {
    if args.len() > PACKET_LEN - HEADER_LEN {
        return Err(too_long());
    }
    let mut buf = [0u8; BUFFER_LEN];
    buf[3..=HEADER_LEN].copy_from_slice(&[target, length, page, command]);
    buf[1 + HEADER_LEN..][..args.len()].copy_from_slice(args);
    Ok(buf)
}

/// Builds the older G-Wolves frame `[00 | 00 length cmd is_wireless args…]`.
pub fn encode_short_frame(
    length: u8,
    command: u8,
    is_wireless: bool,
    args: &[u8],
) -> CoreResult<[u8; BUFFER_LEN]> {
    if args.len() > PACKET_LEN - HEADER_LEN {
        return Err(too_long());
    }
    let mut buf = [0u8; BUFFER_LEN];
    buf[2..5].copy_from_slice(&[length, command, u8::from(is_wireless)]);
    buf[5..5 + args.len()].copy_from_slice(args);
    Ok(buf)
}

pub fn validator() -> FixedReportValidator {
    FixedReportValidator::new(vec![BUFFER_LEN], vec![0x00]).with_checksum(verify_outgoing)
}

/// Lets every read through, and only the writes this driver knows.
fn verify_outgoing(kind: ReportKind, report: &[u8]) -> Result<(), String> {
    if kind != ReportKind::Feature {
        return Err(format!("XVI requires feature reports, got {kind}"));
    }
    if report[1] != 0 {
        return Err("XVI requests start with status 0x00".to_owned());
    }
    let is_short = report[2] != 0;
    let is_allowed = if is_short {
        report[3] & cmd::READ != 0 || SHORT_WRITES.contains(&report[3])
    } else {
        report[6] & cmd::READ != 0 || PAGE_WRITES.contains(&(report[5], report[6]))
    };
    if is_allowed {
        Ok(())
    } else {
        Err("blocked XVI write command".to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// Packet bytes, starting at the status byte.
    Ok(Vec<u8>),
    Pending,
    Asleep,
    Unsupported,
    NoMatch,
}

/// Matches a feature reply to `request` (as built by the encoders above).
pub fn decode_reply(raw: &[u8], request: &[u8; BUFFER_LEN]) -> Reply {
    let request = &request[1..];
    // A frame keeps byte 1 zero; the short form has its length there and its command in byte 2.
    let echo: &[usize] = if request[1] == 0 { &[4, 5] } else { &[2] };
    let packet = if raw.len() > PACKET_LEN {
        &raw[1..=PACKET_LEN]
    } else {
        raw
    };
    if packet.len() < PACKET_LEN || echo.iter().any(|&at| packet[at] != request[at]) {
        return Reply::NoMatch;
    }
    match packet[0] {
        status::OK => Reply::Ok(packet.to_vec()),
        status::PENDING | status::BUSY => Reply::Pending,
        status::ASLEEP | status::OFFLINE => Reply::Asleep,
        status::UNSUPPORTED => Reply::Unsupported,
        _ => Reply::NoMatch,
    }
}

/// Arguments that write a whole stage table.
pub fn encode_dpi_stages(profile: u8, stages: &[DpiStage]) -> CoreResult<Vec<u8>> {
    let count = u8::try_from(stages.len()).unwrap_or(u8::MAX);
    let mut args = vec![profile, count];
    for stage in stages {
        for dpi in [stage.x, stage.effective_y()] {
            let word = u16::try_from(dpi.value()).map_err(|_| CoreError::OutOfRange {
                field: "dpi",
                actual: dpi.to_string(),
                expected: "a 16-bit value".to_owned(),
            })?;
            args.extend_from_slice(&word.to_be_bytes());
        }
    }
    Ok(args)
}

/// Decodes `[profile, count, {x_hi, x_lo, y_hi, y_lo}…]`.
pub fn decode_dpi_stages(data: &[u8], max_stages: u8) -> CoreResult<Vec<DpiStage>> {
    let count = data.get(1).copied().unwrap_or(0);
    let table = data.get(2..).unwrap_or_default();
    if count == 0 || count > max_stages || table.len() < usize::from(count) * 4 {
        return Err(CoreError::Protocol(format!(
            "the mouse reports {count} DPI stages, expected 1..={max_stages}"
        )));
    }
    (0..count)
        .zip(table.as_chunks::<4>().0)
        .map(|(ix, raw)| {
            let x = DpiValue::new(u32::from(u16::from_be_bytes([raw[0], raw[1]])))?;
            let y = u32::from(u16::from_be_bytes([raw[2], raw[3]]));
            let stage = DpiStage::new(ix, x);
            // Single-axis firmware leaves Y at zero.
            Ok(if y == 0 || y == x.value() {
                stage
            } else {
                stage.with_y(DpiValue::new(y)?)
            })
        })
        .collect()
}

const POLLING_CODES: [(PollingRateHz, u8); 7] = [
    (PollingRateHz::Hz125, 0x08),
    (PollingRateHz::Hz250, 0x04),
    (PollingRateHz::Hz500, 0x02),
    (PollingRateHz::Hz1000, 0x01),
    (PollingRateHz::Hz2000, 0x20),
    (PollingRateHz::Hz4000, 0x40),
    (PollingRateHz::Hz8000, 0x80),
];

pub fn encode_polling_rate(rate: PollingRateHz) -> u8 {
    POLLING_CODES
        .iter()
        .find(|(known, _)| *known == rate)
        .map_or(0x01, |(_, code)| *code)
}

pub fn decode_polling_rate(code: u8) -> CoreResult<PollingRateHz> {
    // Some firmware reports 1000 Hz as 0x10.
    let code = if code == 0x10 { 0x01 } else { code };
    POLLING_CODES
        .iter()
        .find(|(_, known)| *known == code)
        .map(|(rate, _)| *rate)
        .ok_or_else(|| CoreError::Protocol(format!("unknown XVI polling code 0x{code:02X}")))
}

pub fn supported_rates(min_hz: u16, max_hz: u16) -> Vec<PollingRateHz> {
    POLLING_CODES
        .iter()
        .map(|(rate, _)| *rate)
        .filter(|rate| (min_hz..=max_hz).contains(&rate.as_hz()))
        .collect()
}

/// Decodes the `[is_charging, percent]` pair.
pub fn decode_battery(data: &[u8]) -> BatteryStatus {
    let percent = data.get(1).copied().filter(|&p| p <= 100);
    let state = match (data.first(), percent) {
        (Some(1), Some(100)) => ChargingState::Full,
        (Some(1), _) => ChargingState::Charging,
        (Some(0), _) => ChargingState::Discharging,
        _ => ChargingState::Unknown,
    };
    BatteryStatus::new(percent, None, state, true)
}

pub fn decode_firmware(data: &[u8]) -> Option<String> {
    let version = data.get(..4)?;
    version.iter().any(|&part| part != 0).then(|| {
        format!(
            "{}.{}.{}.{}",
            version[0], version[1], version[2], version[3]
        )
    })
}
