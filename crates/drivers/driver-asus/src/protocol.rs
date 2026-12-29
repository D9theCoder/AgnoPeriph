//! ASUS ROG / TUF mouse codec: 64-byte unnumbered reports on usage page `0xFF01`.
//!
//! See `docs/protocols/asus-rog.md`.

use agnoperiph_core::{ConnectionKind, CoreError, CoreResult, DpiValue, PollingRateHz};
use agnoperiph_transport::{FixedReportValidator, ReportKind};

use ConnectionKind::{WiredUsb, WirelessDongle24Ghz};

pub const ASUS_VID: u16 = 0x0B05;
pub const USAGE_PAGE: u16 = 0xFF01;
pub const USAGE_ID: u16 = 0x0001;
pub const PACKET_LEN: usize = 64;
/// `hidapi` needs the report id (`0x00`) in front of the packet.
pub const BUFFER_LEN: usize = PACKET_LEN + 1;

/// First two bytes of the reply when the mouse sleeps or refuses the command.
pub const REFUSED: [u8; 2] = [0xFF, 0xAA];

pub const READ_PROFILE: [u8; 3] = [0x12, 0x00, 0x00];
pub const READ_SETTINGS: [u8; 3] = [0x12, 0x04, 0x00];
pub const READ_DPI_XY: [u8; 3] = [0x12, 0x04, 0x02];
pub const READ_DPI_COLORS: [u8; 3] = [0x12, 0x04, 0x03];
pub const READ_LIFT_OFF: [u8; 2] = [0x12, 0x06];
pub const READ_BATTERY: [u8; 2] = [0x12, 0x07];
pub const SAVE: [u8; 2] = [0x50, 0x03];
pub const SET_SETTING: [u8; 2] = [0x51, 0x31];
pub const SET_POWER: [u8; 2] = [0x51, 0x37];
pub const SET_LIFT_OFF: [u8; 6] = [0x51, 0x35, 0xFF, 0x00, 0xFF, 0x00];

pub const ACTIVE_STAGE_FIELD: u8 = 0x09;
/// Unlike the other settings, this write field does not move with the stage count.
pub const ANGLE_TUNING_FIELD: u8 = 0x0B;
pub const MAX_ANGLE_DEG: i8 = 20;

/// Sleep timers in the order of their wire codes `0..=4`.
const SLEEP_SECONDS: [u16; 5] = [60, 120, 180, 300, 600];
const SLEEP_NEVER: u8 = 0xFF;

pub fn sleep_options_s() -> Vec<u16> {
    [&[0], &SLEEP_SECONDS[..]].concat()
}

pub fn encode_sleep(seconds: u16) -> CoreResult<u8> {
    if seconds == 0 {
        return Ok(SLEEP_NEVER);
    }
    (0u8..)
        .zip(SLEEP_SECONDS)
        .find(|(_, known)| *known == seconds)
        .map(|(code, _)| code)
        .ok_or(CoreError::UnsupportedCapability("sleep_timeout"))
}

pub fn decode_sleep(raw: u8) -> Option<u16> {
    if raw == SLEEP_NEVER {
        return Some(0);
    }
    SLEEP_SECONDS.get(usize::from(raw)).copied()
}

/// Settings that follow the DPI stages, both as write fields and in the settings reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    PollingRate = 0,
    Debounce = 1,
    AngleSnapping = 2,
    /// Only read this way: see [`ANGLE_TUNING_FIELD`].
    AngleTuning = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct AsusModel {
    pub pid: u16,
    pub name: &'static str,
    pub connection: ConnectionKind,
    pub stages: u8,
    pub dpi_min: u32,
    pub dpi_max: u32,
    pub dpi_step: u32,
    /// Stages have their own X and Y values and an indicator colour.
    pub has_stage_details: bool,
    pub has_debounce: bool,
    pub has_lift_off: bool,
    pub has_battery: bool,
    /// Sleep timer (`51 37`) and angle tuning, which only the newest firmware has.
    pub has_sleep_and_angle: bool,
}

const fn wired(pid: u16, name: &'static str, stages: u8, dpi_max: u32, dpi_step: u32) -> AsusModel {
    AsusModel {
        pid,
        name,
        connection: WiredUsb,
        stages,
        dpi_min: 100,
        dpi_max,
        dpi_step,
        has_stage_details: false,
        has_debounce: true,
        has_lift_off: false,
        has_battery: false,
        has_sleep_and_angle: false,
    }
}

const fn wireless_family(
    pid: u16,
    name: &'static str,
    connection: ConnectionKind,
    dpi_max: u32,
    has_debounce: bool,
) -> AsusModel {
    AsusModel {
        connection,
        dpi_min: 50,
        has_stage_details: true,
        has_debounce,
        has_lift_off: true,
        has_battery: true,
        ..wired(pid, name, 4, dpi_max, 50)
    }
}

const fn harpe_mini(pid: u16, connection: ConnectionKind) -> AsusModel {
    AsusModel {
        has_sleep_and_angle: true,
        ..wireless_family(pid, HARPE_MINI, connection, 42_000, false)
    }
}

const HARPE: &str = "ROG Harpe Ace Aim Lab Edition";
const GLADIUS_III: &str = "ROG Gladius III Wireless AimPoint";
const HARPE_MINI: &str = "ROG Harpe Ace Mini";

pub const MODELS: &[AsusModel] = &[
    AsusModel {
        has_lift_off: true,
        ..wired(0x1845, "ROG Gladius II", 2, 12_000, 100)
    },
    wired(0x18DD, "ROG Gladius II Core", 2, 6_200, 100),
    wired(0x1898, "TUF Gaming M5", 2, 6_200, 100),
    wired(0x1910, "TUF Gaming M3", 4, 7_000, 100),
    AsusModel {
        has_debounce: false,
        ..wired(0x1A88, "ROG Strix Impact III", 4, 12_000, 50)
    },
    wireless_family(0x1A92, HARPE, WiredUsb, 36_000, true),
    wireless_family(0x1A94, HARPE, WirelessDongle24Ghz, 36_000, true),
    wireless_family(0x1A70, GLADIUS_III, WiredUsb, 36_000, true),
    wireless_family(0x1A72, GLADIUS_III, WirelessDongle24Ghz, 36_000, true),
    harpe_mini(0x1B63, WiredUsb),
    harpe_mini(0x1B65, WirelessDongle24Ghz),
];

pub fn lookup_model(pid: u16) -> Option<AsusModel> {
    MODELS.iter().copied().find(|model| model.pid == pid)
}

impl AsusModel {
    /// Wire value of a DPI: `dpi / step - 1`.
    pub fn encode_dpi(&self, dpi: DpiValue) -> CoreResult<[u8; 2]> {
        let dpi = dpi.value();
        if dpi == 0 || !dpi.is_multiple_of(self.dpi_step) {
            return Err(CoreError::OutOfRange {
                field: "dpi",
                actual: dpi.to_string(),
                expected: format!("steps of {}", self.dpi_step),
            });
        }
        let raw = u16::try_from(dpi / self.dpi_step - 1).unwrap_or(u16::MAX);
        Ok(raw.to_le_bytes())
    }

    pub fn decode_dpi(&self, raw: &[u8]) -> CoreResult<DpiValue> {
        let raw = u32::from(u16::from_le_bytes([raw[0], raw[1]]));
        DpiValue::new((raw + 1) * self.dpi_step)
    }

    pub const fn write_field(&self, field: Field) -> u8 {
        self.stages + field as u8
    }

    pub const fn reply_offset(&self, field: Field) -> usize {
        4 + self.stages as usize * 2 + field as usize * 2
    }
}

pub fn encode_request(bytes: &[u8]) -> [u8; BUFFER_LEN] {
    let mut report = [0u8; BUFFER_LEN];
    report[1..=bytes.len()].copy_from_slice(bytes);
    report
}

pub fn validator() -> FixedReportValidator {
    FixedReportValidator::new(vec![BUFFER_LEN], vec![0x00]).with_checksum(verify_outgoing)
}

fn verify_outgoing(kind: ReportKind, report: &[u8]) -> Result<(), String> {
    if kind != ReportKind::Output {
        return Err(format!("ASUS mice use output reports, got {kind}"));
    }
    match (report[1], report[2], report[3]) {
        // 0x35 without 0xFF starts surface calibration, which needs the user to move the mouse.
        (0x12, ..) | (0x50, 0x03, 0) | (0x51, 0x31, _) | (0x51, 0x35, 0xFF) | (0x51, 0x37, 0) => {
            Ok(())
        }
        (group, command, _) => Err(format!(
            "blocked ASUS command 0x{group:02X} 0x{command:02X}"
        )),
    }
}

const RATES: [PollingRateHz; 4] = [
    PollingRateHz::Hz125,
    PollingRateHz::Hz250,
    PollingRateHz::Hz500,
    PollingRateHz::Hz1000,
];

pub fn supported_rates() -> Vec<PollingRateHz> {
    RATES.to_vec()
}

pub fn encode_polling_rate(rate: PollingRateHz) -> CoreResult<u8> {
    (0u8..)
        .zip(RATES)
        .find(|(_, known)| *known == rate)
        .map(|(index, _)| index)
        .ok_or(CoreError::UnsupportedCapability("polling_rate"))
}

pub fn decode_polling_rate(raw: u8) -> CoreResult<PollingRateHz> {
    RATES
        .get(usize::from(raw & 0x07))
        .copied()
        .ok_or_else(|| CoreError::Protocol(format!("unknown ASUS polling index {raw}")))
}

pub const DEBOUNCE_RANGE_MS: (u8, u8) = (12, 32);

/// The mouse takes 12 to 32 ms in steps of 4, stored as `ms / 4 - 1`.
pub fn encode_debounce(ms: u8) -> CoreResult<u8> {
    let (min, max) = DEBOUNCE_RANGE_MS;
    if (min..=max).contains(&ms) && ms.is_multiple_of(4) {
        Ok(ms / 4 - 1)
    } else {
        Err(CoreError::OutOfRange {
            field: "debounce_ms",
            actual: ms.to_string(),
            expected: "12, 16, 20, 24, 28 or 32 ms".to_owned(),
        })
    }
}

pub const fn decode_debounce(raw: u8) -> Option<u8> {
    match raw {
        2..=7 => Some(raw * 4 + 4),
        _ => None,
    }
}

/// Firmware version, stored as BCD with the major part last.
pub fn decode_firmware(reply: &[u8]) -> Option<String> {
    let parts = reply.get(14..17)?;
    let is_bcd = parts.iter().all(|b| b >> 4 <= 9 && b & 0x0F <= 9);
    (is_bcd && parts != [0, 0, 0])
        .then(|| format!("{:x}.{:02x}.{:02x}", parts[2], parts[1], parts[0]))
}
