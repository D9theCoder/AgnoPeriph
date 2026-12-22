//! VAXEE wireless mouse driver (XE, NP-01, AX, E1 and Sora families).

#![forbid(unsafe_code)]

pub mod protocol;
#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use agnoperiph_core::{
    BatteryMonitor, BatteryStatus, Capabilities, ChargingState, ConnectionKind, CoreError,
    CoreResult, DebounceMs, DeviceId, DeviceInfo, DeviceMatchRule, DpiStage, DpiValue,
    DriverDescriptor, LiftOffDistance, Peripheral, PointerCapabilities, PointerDevice,
    PointerSnapshot, PollingRateHz, VendorKind,
};
use agnoperiph_transport::{GuardedTransport, HidTransport, PacketSink};

use crate::protocol::{
    DEBOUNCE_MS, DPI_MAX, DPI_MIN, DPI_STAGE_COUNT, DPI_STEP, HIGH_RATE_PIDS, MICE, RECEIVER_PIDS,
    REPORT_ID, REPORT_LEN, TWO_BYTE_TRACKING_PIDS, Tracking, USAGE_ID, USAGE_PAGE, VAXEE_VID, cmd,
    decode_polling_rate, decode_reply, encode_polling_rate, encode_request, kind, validator,
};

pub const DRIVER_ID: &str = "vaxee-hid";

const ATTEMPTS: usize = 3;
/// The mouse needs about this long before its answer is ready.
const REPLY_DELAY: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_millis(100)
};

pub fn driver_descriptor() -> DriverDescriptor {
    let receivers = RECEIVER_PIDS
        .iter()
        .map(|&pid| (pid, "VAXEE Mouse", ConnectionKind::WirelessDongle24Ghz));
    let mice = MICE
        .iter()
        .map(|&(pid, name)| (pid, name, ConnectionKind::WiredUsb));
    let rules = receivers
        .chain(mice)
        .map(|(pid, name, connection)| {
            DeviceMatchRule::new(VAXEE_VID, connection, name)
                .with_pid(pid)
                .with_usage_page(USAGE_PAGE)
                .with_usage_id(USAGE_ID)
        })
        .collect();
    DriverDescriptor::new(DRIVER_ID, VendorKind::Vaxee, rules)
}

pub struct VaxeeDevice<T: HidTransport> {
    transport: GuardedTransport<T>,
    info: DeviceInfo,
    pointer_caps: PointerCapabilities,
    /// The tracking setting takes one or two bytes, depending on the firmware.
    tracking_len: u8,
}

impl<T: HidTransport> fmt::Debug for VaxeeDevice<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaxeeDevice")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl<T: HidTransport> VaxeeDevice<T> {
    pub fn open(
        transport: T,
        dry_run: bool,
        sink: Option<Arc<dyn PacketSink>>,
    ) -> CoreResult<Self> {
        let desc = transport.descriptor().clone();
        let is_receiver = RECEIVER_PIDS.contains(&desc.pid);
        let is_mouse = MICE.iter().any(|(pid, _)| *pid == desc.pid);
        if desc.vid != VAXEE_VID || !(is_receiver || is_mouse) {
            return Err(CoreError::Validation(format!(
                "unsupported VAXEE interface {:04X}:{:04X}",
                desc.vid, desc.pid
            )));
        }
        let mut transport = GuardedTransport::new(transport)
            .with_validator(Arc::new(validator()))
            .with_dry_run(dry_run);
        if let Some(sink) = sink {
            transport = transport.with_sink(sink);
        }

        let connection = if is_receiver {
            ConnectionKind::WirelessDongle24Ghz
        } else {
            ConnectionKind::WiredUsb
        };
        let id = DeviceId::new(format!(
            "vaxee:{:04X}:{:04X}:{}",
            desc.vid,
            desc.pid,
            desc.serial_number.as_deref().unwrap_or(&desc.path)
        ));
        let mut info = DeviceInfo::new(
            id,
            VendorKind::Vaxee,
            "VAXEE Mouse",
            connection,
            desc.vid,
            desc.pid,
        );
        if let Some(serial) = desc.serial_number {
            info = info.with_serial_number(serial);
        }

        let mut rates = vec![PollingRateHz::Hz500, PollingRateHz::Hz1000];
        if HIGH_RATE_PIDS.contains(&desc.pid) {
            rates.extend([PollingRateHz::Hz2000, PollingRateHz::Hz4000]);
        }
        let pointer_caps = PointerCapabilities::new(DPI_MIN, DPI_MAX, DPI_STEP, DPI_STAGE_COUNT)
            .with_polling_rates(rates)
            .with_lods(vec![LiftOffDistance::Low, LiftOffDistance::High])
            .with_debounce_range_ms(0, 8)
            .with_motion_sync(true);
        let mut device = Self {
            transport,
            info,
            pointer_caps,
            tracking_len: if TWO_BYTE_TRACKING_PIDS.contains(&desc.pid) {
                2
            } else {
                1
            },
        };
        let pid = device.read(cmd::MOUSE_PID, 2, &[])?;
        let pid = u16::from_le_bytes([pid[0], pid[1]]);
        if let Some((_, name)) = MICE.iter().find(|(known, _)| *known == pid) {
            (*name).clone_into(&mut device.info.model_name);
        }
        device.refresh()?;
        Ok(device)
    }

    pub const fn transport(&self) -> &GuardedTransport<T> {
        &self.transport
    }

    fn exchange(
        &mut self,
        request: &[u8; REPORT_LEN],
        expected_kind: u8,
        min_len: usize,
    ) -> CoreResult<Vec<u8>> {
        let command = request[2];
        for _ in 0..ATTEMPTS {
            if expected_kind == kind::READ {
                self.transport.send_query_feature_report(request)?;
            } else {
                self.transport.send_feature_report(request)?;
            }
            thread::sleep(REPLY_DELAY);
            let mut buf = [0u8; REPORT_LEN];
            buf[0] = REPORT_ID;
            let len = self.transport.get_feature_report(&mut buf)?;
            if let Some(data) = decode_reply(&buf[..len], command, expected_kind)
                && data.len() >= min_len
            {
                return Ok(data.to_vec());
            }
        }
        Err(CoreError::NotConnected(format!(
            "the mouse did not answer VAXEE command 0x{command:02X}"
        )))
    }

    fn read(&mut self, command: u8, len: u8, args: &[u8]) -> CoreResult<Vec<u8>> {
        let request = encode_request(command, kind::READ, len, args)?;
        self.exchange(&request, kind::READ, usize::from(len))
    }

    fn read_u8(&mut self, command: u8) -> CoreResult<u8> {
        Ok(self.read(command, 1, &[])?[0])
    }

    fn write(&mut self, command: u8, data: &[u8]) -> CoreResult<()> {
        let len = u8::try_from(data.len()).unwrap_or(u8::MAX);
        let request = encode_request(command, kind::WRITE, len, data)?;
        if self.transport.is_dry_run() {
            self.transport.send_feature_report(&request)?;
            return Ok(());
        }
        self.exchange(&request, kind::WRITE_ACK, 0)?;
        Ok(())
    }

    fn read_active_stage(&mut self) -> CoreResult<u8> {
        match self.read_u8(cmd::ACTIVE_STAGE)? {
            stage @ 1..=DPI_STAGE_COUNT => Ok(stage - 1),
            other => Err(CoreError::Protocol(format!(
                "unknown VAXEE DPI stage {other}"
            ))),
        }
    }

    fn read_stage(&mut self, ix: u8) -> CoreResult<DpiStage> {
        let data = self.read(cmd::DPI_VALUE, 3, &[ix + 1])?;
        if data[0] != ix + 1 {
            return Err(CoreError::Protocol(format!(
                "VAXEE answered for DPI stage {} instead of {}",
                data[0],
                ix + 1
            )));
        }
        let dpi = u32::from(u16::from_le_bytes([data[1], data[2]]));
        Ok(DpiStage::new(ix, DpiValue::new(dpi)?))
    }

    fn read_tracking(&mut self) -> CoreResult<Tracking> {
        Tracking::decode(&self.read(cmd::TRACKING, self.tracking_len, &[])?)
    }
}

impl<T: HidTransport> Peripheral for VaxeeDevice<T> {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::empty().with_pointer(true).with_battery(true)
    }

    fn refresh(&mut self) -> CoreResult<()> {
        let data = self.read(cmd::FIRMWARE, 2, &[])?;
        let version = u16::from_le_bytes([data[0], data[1]]);
        self.info.firmware_version = Some(format!("{version:x}"));
        Ok(())
    }

    fn as_pointer(&self) -> Option<&dyn PointerDevice> {
        Some(self)
    }

    fn as_pointer_mut(&mut self) -> Option<&mut dyn PointerDevice> {
        Some(self)
    }

    fn as_battery(&self) -> Option<&dyn BatteryMonitor> {
        Some(self)
    }

    fn as_battery_mut(&mut self) -> Option<&mut dyn BatteryMonitor> {
        Some(self)
    }
}

impl<T: HidTransport> BatteryMonitor for VaxeeDevice<T> {
    fn read_battery(&mut self) -> CoreResult<BatteryStatus> {
        let steps = self.read_u8(cmd::BATTERY)?;
        let state = if self.read_u8(cmd::CHARGING)? == 0 {
            ChargingState::Discharging
        } else {
            ChargingState::Charging
        };
        let percent = (steps <= 20).then_some(steps * 5);
        Ok(BatteryStatus::new(percent, None, state, true))
    }
}

impl<T: HidTransport> PointerDevice for VaxeeDevice<T> {
    fn pointer_capabilities(&self) -> PointerCapabilities {
        self.pointer_caps.clone()
    }

    fn read_pointer_state(&mut self) -> CoreResult<PointerSnapshot> {
        let active = self.read_active_stage()?;
        let stages = (0..DPI_STAGE_COUNT)
            .map(|ix| self.read_stage(ix))
            .collect::<CoreResult<Vec<_>>>()?;
        let rate = decode_polling_rate(self.read_u8(cmd::POLLING_RATE)?)?;
        let mut state = PointerSnapshot::new(active, stages, rate);
        match self.read_u8(cmd::LIFT_OFF) {
            Ok(1) => state = state.with_lod(LiftOffDistance::Low),
            Ok(2) => state = state.with_lod(LiftOffDistance::High),
            _ => {}
        }
        if let Ok(index) = self.read_u8(cmd::DEBOUNCE)
            && let Some(&ms) = DEBOUNCE_MS.get(usize::from(index).wrapping_sub(1))
        {
            state = state.with_debounce_ms(DebounceMs::new(ms));
        }
        if let Ok(tracking) = self.read_tracking() {
            state = state.with_motion_sync(tracking.has_motion_sync);
        }
        Ok(state)
    }

    fn set_dpi_stages(&mut self, stages: &[DpiStage], active_ix: u8) -> CoreResult<()> {
        self.pointer_caps.validate_dpi_stages(stages, active_ix)?;
        if stages.len() != usize::from(DPI_STAGE_COUNT) {
            return Err(CoreError::UnsupportedCapability("dpi_stage_count"));
        }
        for (ix, wanted) in (0u8..).zip(stages) {
            if self.read_stage(ix)?.x == wanted.x {
                continue;
            }
            let word = u16::try_from(wanted.x.value()).unwrap_or(u16::MAX);
            let [low, high] = word.to_le_bytes();
            self.write(cmd::DPI_VALUE, &[ix + 1, low, high])?;
        }
        // Selecting the stage again makes a new value for the active stage take effect.
        self.write(cmd::ACTIVE_STAGE, &[active_ix + 1])
    }

    fn set_active_dpi_stage(&mut self, stage_ix: u8) -> CoreResult<()> {
        if stage_ix >= DPI_STAGE_COUNT {
            return Err(CoreError::OutOfRange {
                field: "active_dpi_stage",
                actual: stage_ix.to_string(),
                expected: format!("0..{DPI_STAGE_COUNT}"),
            });
        }
        self.write(cmd::ACTIVE_STAGE, &[stage_ix + 1])
    }

    fn set_polling_rate(&mut self, rate: PollingRateHz) -> CoreResult<()> {
        self.pointer_caps.validate_polling_rate(rate)?;
        if rate > PollingRateHz::Hz1000 && !self.read_tracking()?.is_competitive {
            return Err(CoreError::Validation(
                "rates above 1000 Hz need the competitive tracking mode of the mouse".to_owned(),
            ));
        }
        self.write(cmd::POLLING_RATE, &[encode_polling_rate(rate)?])
    }

    fn set_lod(&mut self, lod: LiftOffDistance) -> CoreResult<()> {
        self.pointer_caps.validate_lod(lod)?;
        let code = if lod == LiftOffDistance::Low { 1 } else { 2 };
        self.write(cmd::LIFT_OFF, &[code])
    }

    fn set_debounce_ms(&mut self, debounce: DebounceMs) -> CoreResult<()> {
        self.pointer_caps.validate_debounce(debounce)?;
        let index = (1u8..)
            .zip(DEBOUNCE_MS)
            .find(|(_, ms)| *ms == debounce.value())
            .map(|(index, _)| index)
            .ok_or_else(|| CoreError::OutOfRange {
                field: "debounce_ms",
                actual: debounce.to_string(),
                expected: "0, 2, 3, 4 or 8 ms".to_owned(),
            })?;
        self.write(cmd::DEBOUNCE, &[index])
    }

    fn set_motion_sync(&mut self, enabled: bool) -> CoreResult<()> {
        let mut tracking = self.read_tracking()?;
        tracking.has_motion_sync = enabled;
        let data = tracking.encode(self.tracking_len);
        self.write(cmd::TRACKING, &data)
    }
}
