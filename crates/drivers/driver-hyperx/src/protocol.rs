//! HyperX "universal" codec: numbered 64-byte reports `[cmd, sub, payload…]`.
//!
//! See `docs/protocols/hyperx-universal.md`.

use agnoperiph_core::{ConnectionKind, CoreError, CoreResult, DpiStage, DpiValue, PollingRateHz};
use agnoperiph_transport::{FixedReportValidator, ReportKind};

pub const HYPERX_VID: u16 = 0x03F0;
pub const REPORT_LEN: usize = 64;
pub const ACK_REPORT_ID: u8 = 0xFF;
pub const MAX_STAGES: u8 = 5;
pub const DPI_MIN: u32 = 50;
pub const DPI_MAX: u32 = 26_000;
pub const DPI_STEP: u32 = 50;
/// Reads use the live slot; writes use the onboard slot, which the mouse also applies.
const ONBOARD_SLOT: [u8; 2] = [1, 0];

pub mod cmd {
    pub const DEVICE_INFO: [u8; 2] = [0x10, 0x01];
    pub const WRITE_DPI: [u8; 2] = [0x32, 0x01];
    pub const READ_DPI: [u8; 2] = [0x32, 0x02];
    pub const WRITE_SENSOR: [u8; 2] = [0x36, 0x01];
    pub const READ_SENSOR: [u8; 2] = [0x36, 0x02];
    pub const BATTERY: [u8; 2] = [0x50, 0x02];
    pub const CONNECTION: [u8; 2] = [0x52, 0x01];

    /// Everything this driver may send. `12 01` resets the mouse and must never be added.
    pub const ALLOWED: &[[u8; 2]] = &[
        DEVICE_INFO,
        WRITE_DPI,
        READ_DPI,
        WRITE_SENSOR,
        READ_SENSOR,
        BATTERY,
        CONNECTION,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct HyperxProduct {
    pub pid: u16,
    pub name: &'static str,
    pub connection: ConnectionKind,
    pub usage_page: u16,
    pub usage_id: u16,
    pub has_motion_sync: bool,
}

const fn haste_2_s(pid: u16, connection: ConnectionKind) -> HyperxProduct {
    HyperxProduct {
        pid,
        name: "HyperX Pulsefire Haste 2 S",
        connection,
        usage_page: 0xFF90,
        usage_id: 0xFF00,
        has_motion_sync: true,
    }
}

const fn haste_2_wireless(pid: u16, connection: ConnectionKind) -> HyperxProduct {
    HyperxProduct {
        pid,
        name: "HyperX Pulsefire Haste 2 Wireless",
        connection,
        usage_page: 0xFF00,
        usage_id: 0x0001,
        has_motion_sync: false,
    }
}

pub const PRODUCTS: &[HyperxProduct] = &[
    haste_2_s(0x0AB8, ConnectionKind::WiredUsb),
    haste_2_s(0x0BB8, ConnectionKind::WirelessDongle24Ghz),
    haste_2_wireless(0x0D97, ConnectionKind::WiredUsb),
    haste_2_wireless(0x0F98, ConnectionKind::WirelessDongle24Ghz),
];

pub fn lookup_product(pid: u16) -> Option<HyperxProduct> {
    PRODUCTS.iter().copied().find(|product| product.pid == pid)
}

pub fn encode_command(command: [u8; 2], payload: &[u8]) -> [u8; REPORT_LEN] {
    let mut report = [0u8; REPORT_LEN];
    report[..2].copy_from_slice(&command);
    report[2..2 + payload.len()].copy_from_slice(payload);
    report
}

pub fn validator() -> FixedReportValidator {
    let ids = cmd::ALLOWED.iter().map(|command| command[0]).collect();
    FixedReportValidator::new(vec![REPORT_LEN], ids).with_checksum(verify_outgoing)
}

fn verify_outgoing(kind: ReportKind, report: &[u8]) -> Result<(), String> {
    if kind == ReportKind::Output && cmd::ALLOWED.contains(&[report[0], report[1]]) {
        Ok(())
    } else {
        Err(format!(
            "blocked HyperX command 0x{:02X} 0x{:02X}",
            report[0], report[1]
        ))
    }
}

/// Returns the payload when `raw` answers the read `command`.
pub fn match_reply(raw: &[u8], command: [u8; 2]) -> Option<Vec<u8>> {
    let is_reply = raw.len() > 2 && raw[0] == command[0] + 1 && raw[1] == command[1];
    is_reply.then(|| raw[2..].to_vec())
}

/// Returns the status when `raw` acknowledges `command`; zero means accepted.
pub fn match_ack(raw: &[u8], command: [u8; 2]) -> Option<u8> {
    let is_ack = raw.len() >= 17
        && raw[..2] == [ACK_REPORT_ID, 0x01]
        && (raw[14] == command[0] || raw[14] == command[0] + 1)
        && raw[15] == command[1];
    is_ack.then(|| raw[16])
}

const RATES: [(PollingRateHz, u8); 4] = [
    (PollingRateHz::Hz125, 0x40),
    (PollingRateHz::Hz250, 0x20),
    (PollingRateHz::Hz500, 0x10),
    (PollingRateHz::Hz1000, 0x08),
];

pub fn supported_rates() -> Vec<PollingRateHz> {
    RATES.iter().map(|(rate, _)| *rate).collect()
}

/// One table that carries the report rate and all five physical stage slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DpiTable {
    pub rate: PollingRateHz,
    pub enabled_mask: u8,
    pub active_slot: u8,
    /// `[dpi_low, dpi_high, r, g, b]` of each physical slot.
    pub slots: [[u8; 5]; MAX_STAGES as usize],
}

impl DpiTable {
    pub fn decode(payload: &[u8]) -> CoreResult<Self> {
        let invalid = || CoreError::Protocol("invalid HyperX DPI table".to_owned());
        let table = payload
            .get(3..3 + usize::from(MAX_STAGES) * 5)
            .ok_or_else(invalid)?;
        let mut slots = [[0; 5]; MAX_STAGES as usize];
        for (slot, raw) in slots.iter_mut().zip(table.as_chunks::<5>().0) {
            *slot = *raw;
        }
        let table = Self {
            rate: RATES
                .iter()
                .find(|(_, code)| *code == payload[0])
                .map(|(rate, _)| *rate)
                .ok_or_else(invalid)?,
            enabled_mask: payload[1] & 0x1F,
            active_slot: payload[2],
            slots,
        };
        if table.enabled_mask == 0 {
            return Err(invalid());
        }
        Ok(table)
    }

    pub fn encode(&self) -> CoreResult<Vec<u8>> {
        let code = RATES
            .iter()
            .find(|(rate, _)| *rate == self.rate)
            .map(|(_, code)| *code)
            .ok_or(CoreError::UnsupportedCapability("polling_rate"))?;
        let mut payload = ONBOARD_SLOT.to_vec();
        payload.extend([code, self.enabled_mask, self.active_slot]);
        payload.extend(self.slots.iter().flatten());
        Ok(payload)
    }

    pub fn enabled_slots(&self) -> Vec<u8> {
        (0..MAX_STAGES)
            .filter(|slot| self.enabled_mask & (1 << slot) != 0)
            .collect()
    }

    /// The enabled slots, renumbered from zero, and the position of the active one.
    pub fn stages(&self) -> CoreResult<(Vec<DpiStage>, u8)> {
        let enabled = self.enabled_slots();
        let active = (0u8..)
            .zip(&enabled)
            .find(|(_, slot)| **slot == self.active_slot)
            .map_or(0, |(position, _)| position);
        let stages = (0u8..)
            .zip(&enabled)
            .map(|(position, &slot)| {
                let raw = self.slots[usize::from(slot)];
                let dpi = (u32::from(u16::from_le_bytes([raw[0], raw[1]])) + 1) * DPI_STEP;
                Ok(DpiStage::new(position, DpiValue::new(dpi)?))
            })
            .collect::<CoreResult<_>>()?;
        Ok((stages, active))
    }

    /// Stores `stages`. Slots keep their place while the stage count stays the same, and keep
    /// their colours in every case.
    pub fn set_stages(&mut self, stages: &[DpiStage], active_ix: u8) {
        let mut slots = self.enabled_slots();
        if slots.len() != stages.len() {
            slots = (0..MAX_STAGES).take(stages.len()).collect();
        }
        self.enabled_mask = slots.iter().fold(0, |mask, slot| mask | (1 << slot));
        for (&slot, stage) in slots.iter().zip(stages) {
            let raw = u16::try_from(stage.x.value() / DPI_STEP - 1).unwrap_or(u16::MAX);
            self.slots[usize::from(slot)][..2].copy_from_slice(&raw.to_le_bytes());
        }
        self.active_slot = slots[usize::from(active_ix)];
    }
}

pub const MAX_ANGLE_DEG: i8 = 30;

/// `[angle_snapping, angle, has_angle, lift_off, motion_sync]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SensorSettings(pub [u8; 5]);

impl SensorSettings {
    pub const ANGLE_SNAPPING: usize = 0;
    pub const ANGLE: usize = 1;
    pub const HAS_ANGLE: usize = 2;
    pub const LIFT_OFF: usize = 3;
    pub const MOTION_SYNC: usize = 4;

    pub fn decode(payload: &[u8]) -> CoreResult<Self> {
        payload
            .first_chunk::<5>()
            .copied()
            .map(Self)
            .ok_or_else(|| CoreError::Protocol("invalid HyperX sensor settings".to_owned()))
    }

    /// The angle in effect: the stored value counts only while it is switched on.
    pub fn angle_deg(self) -> i8 {
        if self.0[Self::HAS_ANGLE] == 0 {
            0
        } else {
            self.0[Self::ANGLE].cast_signed()
        }
    }

    pub fn encode(self) -> Vec<u8> {
        [&ONBOARD_SLOT[..], &self.0].concat()
    }
}

/// Reads the firmware version from the device-info payload (four BCD digits).
pub fn decode_firmware(payload: &[u8]) -> Option<String> {
    let (low, high) = (*payload.get(41)?, *payload.get(42)?);
    let digits = [high >> 4, high & 0x0F, low >> 4, low & 0x0F];
    (digits != [0; 4] && digits.iter().all(|&digit| digit <= 9))
        .then(|| format!("{}.{}.{}.{}", digits[0], digits[1], digits[2], digits[3]))
}
