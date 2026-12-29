//! CompX Report-8 codec: 17-byte frames, `0x55` checksums, flash layout and DPI encodings.
//!
//! See `docs/protocols/compx-report8.md`. The Lamzu, Pulsar and ATK/VGN drivers build their
//! frames with the functions in this module.

use agnoperiph_core::{
    BatteryStatus, ChargingState, CoreError, CoreResult, DpiStage, DpiValue, PollingRateHz,
};
use agnoperiph_transport::{FixedReportValidator, ReportKind};

pub const REPORT_ID: u8 = 0x08;
/// The Areson bridge (`25A7`) answers Report-8 requests on this input report.
pub const ARESON_REPLY_REPORT_ID: u8 = 0x09;
pub const PACKET_LEN: usize = 17;
pub const MAX_PAYLOAD: usize = 10;
pub const CHECKSUM_TARGET: u8 = 0x55;

pub mod command {
    pub const HANDSHAKE: u8 = 0x01;
    pub const DEVICE_ONLINE: u8 = 0x03;
    pub const BATTERY: u8 = 0x04;
    pub const WRITE_FLASH: u8 = 0x07;
    pub const READ_FLASH: u8 = 0x08;
    pub const GET_PROFILE: u8 = 0x0E;
    pub const SET_PROFILE: u8 = 0x0F;
    pub const FIRMWARE: u8 = 0x12;

    /// Everything this driver may send. Pairing, factory reset, upgrade and unpair stay out.
    pub const ALLOWED: &[u8] = &[
        HANDSHAKE,
        DEVICE_ONLINE,
        BATTERY,
        WRITE_FLASH,
        READ_FLASH,
        GET_PROFILE,
        SET_PROFILE,
        FIRMWARE,
    ];
}

pub mod flash {
    pub const POLL_RATE: u16 = 0;
    pub const DPI_STAGE_COUNT: u16 = 2;
    pub const ACTIVE_DPI_STAGE: u16 = 4;
    pub const LIFT_OFF_DISTANCE: u16 = 10;
    pub const DPI_STAGES: u16 = 12;
    pub const DEBOUNCE_MS: u16 = 169;
    pub const MOTION_SYNC: u16 = 171;
    pub const SLEEP: u16 = 173;
    pub const ANGLE_SNAPPING: u16 = 175;
    pub const RIPPLE_CONTROL: u16 = 177;
    /// A second timer. Some brands keep it equal to [`SLEEP`]; Pulsar's Nordic mice use only it.
    pub const PERFORMANCE_TIME: u16 = 183;
    pub const ANGLE_TUNING: u16 = 189;
    /// The firmware ignores [`ANGLE_TUNING`] until this byte is 1.
    pub const ANGLE_TUNING_ENABLED: u16 = 191;
    /// PAW3955 mice keep six-byte stage records here instead of at [`DPI_STAGES`].
    pub const DPI_STAGES_3955: u16 = 6912;
}

/// Both sleep timers count in steps of ten seconds.
pub const SLEEP_UNIT_S: u16 = 10;
pub const MAX_ANGLE_DEG: i8 = 30;

/// Sleep timers of the Lamzu Atlantis family, in [`SLEEP_UNIT_S`] steps.
pub const SLEEP_UNITS_LAMZU: &[u8] = &[1, 3, 6, 30, 60, 180];
/// Sleep timers of the Pulsar and Teevolution family, in [`SLEEP_UNIT_S`] steps.
pub const SLEEP_UNITS_PULSAR: &[u8] = &[1, 3, 6, 12, 30, 60, 180];

pub fn sleep_options_s(units: &[u8]) -> Vec<u16> {
    units.iter().map(|&n| u16::from(n) * SLEEP_UNIT_S).collect()
}

fn sum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b))
}

/// Byte that brings `bytes` to a total of `0x55`.
pub fn compute_checksum(bytes: &[u8]) -> u8 {
    CHECKSUM_TARGET.wrapping_sub(sum(bytes))
}

pub fn is_checksum_valid(bytes: &[u8]) -> bool {
    !bytes.is_empty() && sum(bytes) == CHECKSUM_TARGET
}

/// Appends the checksum that every flash field carries.
pub fn seal_field(values: &[u8]) -> Vec<u8> {
    let mut out = values.to_vec();
    out.push(compute_checksum(values));
    out
}

/// Builds `[08, cmd, 0, addr_hi, addr_lo, len, data…, checksum]`.
///
/// `declared_len` differs from `data.len()` only for flash reads, which send no data.
pub fn encode_frame(
    cmd: u8,
    address: u16,
    declared_len: u8,
    data: &[u8],
) -> CoreResult<[u8; PACKET_LEN]> {
    if data.len() > MAX_PAYLOAD || usize::from(declared_len) > MAX_PAYLOAD {
        return Err(CoreError::OutOfRange {
            field: "compx_payload_len",
            actual: data.len().max(usize::from(declared_len)).to_string(),
            expected: format!("0..={MAX_PAYLOAD}"),
        });
    }
    let mut frame = [0u8; PACKET_LEN];
    frame[0] = REPORT_ID;
    frame[1] = cmd;
    frame[3..5].copy_from_slice(&address.to_be_bytes());
    frame[5] = declared_len;
    frame[6..6 + data.len()].copy_from_slice(data);
    frame[16] = compute_checksum(&frame[..16]);
    Ok(frame)
}

pub fn validator() -> FixedReportValidator {
    FixedReportValidator::new(vec![PACKET_LEN], vec![REPORT_ID]).with_checksum(verify_outgoing)
}

fn verify_outgoing(kind: ReportKind, report: &[u8]) -> Result<(), String> {
    if !matches!(kind, ReportKind::Output | ReportKind::Feature) {
        return Err(format!("CompX sends output or feature reports, got {kind}"));
    }
    if !command::ALLOWED.contains(&report[1]) {
        return Err(format!("blocked CompX command 0x{:02X}", report[1]));
    }
    if !is_checksum_valid(report) {
        return Err("CompX 0x55 checksum mismatch".to_owned());
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reply {
    pub command: u8,
    pub status: u8,
    pub address: u16,
    pub declared_len: u8,
    pub payload: [u8; MAX_PAYLOAD],
}

pub fn decode_reply(raw: &[u8]) -> Option<Reply> {
    if raw.len() < PACKET_LEN || !matches!(raw[0], REPORT_ID | ARESON_REPLY_REPORT_ID) {
        return None;
    }
    let mut frame = [0u8; PACKET_LEN];
    frame.copy_from_slice(&raw[..PACKET_LEN]);
    // The checksum always counts report 8, also when the Areson bridge answers on report 9.
    frame[0] = REPORT_ID;
    if !is_checksum_valid(&frame) {
        return None;
    }
    let mut payload = [0u8; MAX_PAYLOAD];
    payload.copy_from_slice(&frame[6..16]);
    Some(Reply {
        command: frame[1],
        status: frame[2],
        address: u16::from_be_bytes([frame[3], frame[4]]),
        declared_len: frame[5],
        payload,
    })
}

/// How one sensor family stores a DPI stage in flash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DpiEncoding {
    /// Ten bits of `dpi / 50 - 1`.
    Flat50,
    /// [`Self::Flat50`], with a flag that doubles the value from 30,100 DPI.
    Flat50Doubled,
    /// PAW3955: 1-DPI steps in 18 bits, doubled from 42,002 DPI, in six-byte records.
    Sensor3955,
    /// OM76: three bands of 10, 100 and 200 DPI steps.
    Om76,
}

impl DpiEncoding {
    pub const fn stride(self) -> u16 {
        match self {
            Self::Sensor3955 => 6,
            _ => 4,
        }
    }

    pub const fn stages_address(self) -> u16 {
        match self {
            Self::Sensor3955 => flash::DPI_STAGES_3955,
            _ => flash::DPI_STAGES,
        }
    }
}

fn unsupported_dpi(dpi: u32, expected: &str) -> CoreError {
    CoreError::OutOfRange {
        field: "dpi",
        actual: dpi.to_string(),
        expected: expected.to_owned(),
    }
}

fn low_byte(value: u32) -> u8 {
    value.to_le_bytes()[0]
}

/// Packs one axis into its low byte and the nibble it owns in the flags byte.
fn encode_ten_bit_axis(encoding: DpiEncoding, dpi: u32) -> CoreResult<(u8, u8)> {
    let (raw, band) = match encoding {
        DpiEncoding::Om76 => match dpi {
            10..=10_000 if dpi.is_multiple_of(10) => (dpi / 10 - 1, 0),
            10_100..=30_000 if dpi.is_multiple_of(100) => (dpi / 100, 2),
            30_200..=45_000 if dpi.is_multiple_of(200) => (dpi / 200, 3),
            _ => {
                return Err(unsupported_dpi(
                    dpi,
                    "10-10,000 by 10, 10,100-30,000 by 100 or 30,200-45,000 by 200",
                ));
            }
        },
        DpiEncoding::Flat50Doubled if dpi >= 30_100 => {
            if !dpi.is_multiple_of(100) {
                return Err(unsupported_dpi(dpi, "steps of 100 above 30,000"));
            }
            (dpi / 2 / 50 - 1, 1)
        }
        _ => {
            if dpi < 50 || !dpi.is_multiple_of(50) {
                return Err(unsupported_dpi(dpi, "steps of 50 from 50"));
            }
            (dpi / 50 - 1, 0)
        }
    };
    if raw > 0x3FF {
        return Err(unsupported_dpi(dpi, "a value that fits ten bits"));
    }
    Ok((low_byte(raw), (low_byte(raw >> 8) << 2) | band))
}

fn decode_ten_bit_axis(encoding: DpiEncoding, low: u8, nibble: u8) -> Option<u32> {
    let raw = (u32::from((nibble >> 2) & 0x03) << 8) | u32::from(low);
    let band = nibble & 0x03;
    match (encoding, band) {
        (DpiEncoding::Om76, 0) => (raw <= 999).then_some((raw + 1) * 10),
        (DpiEncoding::Om76, 2) => (101..=300).contains(&raw).then_some(raw * 100),
        (DpiEncoding::Om76, 3) => (151..=225).contains(&raw).then_some(raw * 200),
        (DpiEncoding::Om76, _) => None,
        (DpiEncoding::Flat50Doubled, _) => Some(((raw + 1) * 50) << band.count_ones()),
        _ => Some((raw + 1) * 50),
    }
}

/// First DPI that a PAW3955 record stores at half value.
const SENSOR_3955_DOUBLED_FROM: u32 = 42_002;

pub fn encode_dpi_stage(encoding: DpiEncoding, stage: &DpiStage) -> CoreResult<Vec<u8>> {
    let axes = [stage.x.value(), stage.effective_y().value()];
    if encoding == DpiEncoding::Sensor3955 {
        let mut fields = Vec::with_capacity(5);
        let mut flags = 0;
        for (n, dpi) in axes.into_iter().enumerate() {
            let doubled = dpi >= SENSOR_3955_DOUBLED_FROM;
            if dpi == 0 || (doubled && !dpi.is_multiple_of(2)) {
                return Err(unsupported_dpi(dpi, "even values above 42,000"));
            }
            let raw = if doubled { dpi / 2 } else { dpi } - 1;
            let [low, high, extra, _] = raw.to_le_bytes();
            fields.extend_from_slice(&[low, high]);
            flags |= ((extra << 2) | u8::from(doubled)) << (4 * n);
        }
        fields.push(flags);
        return Ok(seal_field(&fields));
    }
    let (x_low, x_nibble) = encode_ten_bit_axis(encoding, axes[0])?;
    let (y_low, y_nibble) = encode_ten_bit_axis(encoding, axes[1])?;
    Ok(seal_field(&[x_low, y_low, x_nibble | (y_nibble << 4)]))
}

pub fn decode_dpi_stage(encoding: DpiEncoding, index: u8, field: &[u8]) -> CoreResult<DpiStage> {
    let invalid = || CoreError::Protocol(format!("invalid CompX DPI record for stage {index}"));
    let stride = usize::from(encoding.stride());
    if field.len() < stride || !is_checksum_valid(&field[..stride]) {
        return Err(invalid());
    }
    let (x, y) = if encoding == DpiEncoding::Sensor3955 {
        let axis = |low: u8, high: u8, nibble: u8| {
            let raw = u32::from_le_bytes([low, high, (nibble >> 2) & 0x03, 0]);
            (raw + 1) << (nibble & 0x03).count_ones()
        };
        (
            axis(field[0], field[1], field[4] & 0x0F),
            axis(field[2], field[3], field[4] >> 4),
        )
    } else {
        (
            decode_ten_bit_axis(encoding, field[0], field[2] & 0x0F).ok_or_else(invalid)?,
            decode_ten_bit_axis(encoding, field[1], field[2] >> 4).ok_or_else(invalid)?,
        )
    };
    let stage = DpiStage::new(index, DpiValue::new(x)?);
    Ok(if x == y {
        stage
    } else {
        stage.with_y(DpiValue::new(y)?)
    })
}

const POLLING_CODES: [(PollingRateHz, u8); 7] = [
    (PollingRateHz::Hz125, 0x08),
    (PollingRateHz::Hz250, 0x04),
    (PollingRateHz::Hz500, 0x02),
    (PollingRateHz::Hz1000, 0x01),
    (PollingRateHz::Hz2000, 0x10),
    (PollingRateHz::Hz4000, 0x20),
    (PollingRateHz::Hz8000, 0x40),
];

pub fn encode_polling_rate(rate: PollingRateHz) -> u8 {
    POLLING_CODES
        .iter()
        .find(|(known, _)| *known == rate)
        .map_or(0x01, |(_, code)| *code)
}

pub fn decode_polling_rate(code: u8) -> CoreResult<PollingRateHz> {
    POLLING_CODES
        .iter()
        .find(|(_, known)| *known == code)
        .map(|(rate, _)| *rate)
        .ok_or_else(|| CoreError::Protocol(format!("unknown CompX polling code 0x{code:02X}")))
}

pub fn supported_rates(max_hz: u16) -> Vec<PollingRateHz> {
    POLLING_CODES
        .iter()
        .map(|(rate, _)| *rate)
        .filter(|rate| rate.as_hz() <= max_hz)
        .collect()
}

pub fn decode_battery(payload: &[u8; MAX_PAYLOAD]) -> BatteryStatus {
    let percent = (payload[0] <= 100).then_some(payload[0]);
    let state = match payload[1] {
        0 => ChargingState::Discharging,
        1 => ChargingState::Charging,
        _ => ChargingState::Unknown,
    };
    let millivolts = u16::from_be_bytes([payload[2], payload[3]]);
    BatteryStatus::new(percent, (millivolts > 0).then_some(millivolts), state, true)
}

pub fn decode_firmware(payload: &[u8; MAX_PAYLOAD]) -> Option<String> {
    (payload[0] != 0 || payload[1] != 0).then(|| format!("v{}.{:02X}", payload[0], payload[1]))
}
