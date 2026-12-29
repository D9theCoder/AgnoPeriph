//! ASUS ROG and TUF mouse driver.

#![forbid(unsafe_code)]

pub mod protocol;
#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use agnoperiph_core::{
    BatteryMonitor, BatteryStatus, Capabilities, ChargingState, CoreError, CoreResult, DebounceMs,
    DeviceId, DeviceInfo, DeviceMatchRule, DpiStage, DriverDescriptor, LiftOffDistance, Peripheral,
    PointerCapabilities, PointerDevice, PointerSnapshot, PollingRateHz, RgbColor, VendorKind,
};
use agnoperiph_transport::{GuardedTransport, HidTransport, PacketSink, ReadMatch};

use crate::protocol::{
    ACTIVE_STAGE_FIELD, ANGLE_TUNING_FIELD, ASUS_VID, AsusModel, DEBOUNCE_RANGE_MS, Field,
    MAX_ANGLE_DEG, MODELS, PACKET_LEN, READ_BATTERY, READ_DPI_COLORS, READ_DPI_XY, READ_LIFT_OFF,
    READ_PROFILE, READ_SETTINGS, REFUSED, SAVE, SET_LIFT_OFF, SET_POWER, SET_SETTING, USAGE_ID,
    USAGE_PAGE, decode_debounce, decode_firmware, decode_polling_rate, decode_sleep,
    encode_debounce, encode_polling_rate, encode_request, encode_sleep, lookup_model,
    sleep_options_s, supported_rates, validator,
};

pub const DRIVER_ID: &str = "asus-rog";

const READ_TIMEOUT: Duration = Duration::from_millis(1000);
const MAX_READ_ATTEMPTS: usize = 64;
/// The first command after an idle spell is refused while the mouse wakes up.
const WAKE_ATTEMPTS: usize = 2;
const WAKE_DELAY: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_millis(300)
};

pub fn driver_descriptor() -> DriverDescriptor {
    let rules = MODELS
        .iter()
        .map(|model| {
            DeviceMatchRule::new(ASUS_VID, model.connection, model.name)
                .with_pid(model.pid)
                .with_usage_page(USAGE_PAGE)
                .with_usage_id(USAGE_ID)
        })
        .collect();
    DriverDescriptor::new(DRIVER_ID, VendorKind::Asus, rules)
}

pub struct AsusDevice<T: HidTransport> {
    transport: GuardedTransport<T>,
    model: AsusModel,
    info: DeviceInfo,
}

impl<T: HidTransport> fmt::Debug for AsusDevice<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsusDevice")
            .field("model", &self.model)
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl<T: HidTransport> AsusDevice<T> {
    pub fn open(
        transport: T,
        dry_run: bool,
        sink: Option<Arc<dyn PacketSink>>,
    ) -> CoreResult<Self> {
        let desc = transport.descriptor().clone();
        let model = lookup_model(desc.pid)
            .filter(|_| desc.vid == ASUS_VID)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "unsupported ASUS interface {:04X}:{:04X}",
                    desc.vid, desc.pid
                ))
            })?;
        let mut transport = GuardedTransport::new(transport)
            .with_validator(Arc::new(validator()))
            .with_dry_run(dry_run);
        if let Some(sink) = sink {
            transport = transport.with_sink(sink);
        }
        let id = DeviceId::new(format!(
            "asus:{:04X}:{:04X}:{}",
            desc.vid,
            desc.pid,
            desc.serial_number.as_deref().unwrap_or(&desc.path)
        ));
        let mut info = DeviceInfo::new(
            id,
            VendorKind::Asus,
            model.name,
            model.connection,
            desc.vid,
            desc.pid,
        );
        if let Some(serial) = desc.serial_number {
            info = info.with_serial_number(serial);
        }
        let mut device = Self {
            transport,
            model,
            info,
        };
        device.refresh()?;
        Ok(device)
    }

    pub const fn transport(&self) -> &GuardedTransport<T> {
        &self.transport
    }

    /// Sends `request` and returns the reply that echoes its first `echo_len` bytes.
    fn exchange(
        &mut self,
        request: &[u8],
        echo_len: usize,
        is_read: bool,
    ) -> CoreResult<[u8; PACKET_LEN]> {
        let report = encode_request(request);
        if !is_read && self.transport.is_dry_run() {
            self.transport.send_output_report(&report)?;
            return Ok([0; PACKET_LEN]);
        }
        for attempt in 0..WAKE_ATTEMPTS {
            if attempt > 0 {
                thread::sleep(WAKE_DELAY);
            }
            let _ = self.transport.drain_input_reports();
            if is_read {
                self.transport.send_query_output_report(&report)?;
            } else {
                self.transport.send_output_report(&report)?;
            }
            let mut buf = [0u8; PACKET_LEN];
            let matched = self.transport.try_read_matching_input(
                &mut buf,
                READ_TIMEOUT,
                MAX_READ_ATTEMPTS,
                |frame| -> CoreResult<Option<Option<[u8; PACKET_LEN]>>> {
                    if frame.starts_with(&REFUSED) {
                        return Ok(Some(None));
                    }
                    if frame.len() < 17 || !frame.starts_with(&request[..echo_len]) {
                        return Ok(None);
                    }
                    let mut reply = [0u8; PACKET_LEN];
                    reply[..frame.len()].copy_from_slice(frame);
                    Ok(Some(Some(reply)))
                },
            )?;
            match matched {
                ReadMatch::Matched(Some(reply)) => return Ok(reply),
                ReadMatch::Matched(None) => {}
                ReadMatch::TimedOut => break,
                ReadMatch::WindowExhausted => {
                    return Err(CoreError::Protocol(
                        "no matching reply from the ASUS mouse".to_owned(),
                    ));
                }
            }
        }
        Err(CoreError::NotConnected(
            "the ASUS mouse is asleep or refused the command".to_owned(),
        ))
    }

    fn read(&mut self, request: &[u8]) -> CoreResult<[u8; PACKET_LEN]> {
        self.exchange(request, request.len(), true)
    }

    fn write_field(&mut self, field: u8, value: &[u8]) -> CoreResult<()> {
        let mut request = vec![SET_SETTING[0], SET_SETTING[1], field, 0x00];
        request.extend_from_slice(value);
        self.exchange(&request, 3, false)?;
        Ok(())
    }

    /// Stores the live settings in the onboard profile.
    fn save(&mut self) -> CoreResult<()> {
        self.exchange(&SAVE, SAVE.len(), false)?;
        Ok(())
    }

    fn read_stages(&mut self, settings: &[u8; PACKET_LEN]) -> CoreResult<Vec<DpiStage>> {
        let model = self.model;
        if !model.has_stage_details {
            return (0..model.stages)
                .map(|ix| {
                    let at = 4 + usize::from(ix) * 2;
                    Ok(DpiStage::new(ix, model.decode_dpi(&settings[at..at + 2])?))
                })
                .collect();
        }
        let axes = self.read(&READ_DPI_XY)?;
        let colors = self.read(&READ_DPI_COLORS)?;
        (0..model.stages)
            .map(|ix| {
                let at = 4 + usize::from(ix) * 4;
                let x = model.decode_dpi(&axes[at..at + 2])?;
                let y = model.decode_dpi(&axes[at + 2..at + 4])?;
                let rgb = &colors[4 + usize::from(ix) * 3..][..3];
                let stage = DpiStage::new(ix, x)
                    .with_indicator_color(RgbColor::new(rgb[0], rgb[1], rgb[2]));
                Ok(if y == x { stage } else { stage.with_y(y) })
            })
            .collect()
    }

    fn read_active_stage(&mut self) -> CoreResult<u8> {
        let one_based = self.read(&READ_PROFILE)?[11];
        if one_based == 0 || one_based > self.model.stages {
            return Err(CoreError::Protocol(format!(
                "the ASUS mouse reports DPI stage {one_based}"
            )));
        }
        Ok(one_based - 1)
    }

    fn check_stage(&self, stage_ix: u8) -> CoreResult<()> {
        if stage_ix < self.model.stages {
            return Ok(());
        }
        Err(CoreError::OutOfRange {
            field: "active_dpi_stage",
            actual: stage_ix.to_string(),
            expected: format!("0..{}", self.model.stages),
        })
    }
}

impl<T: HidTransport> Peripheral for AsusDevice<T> {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::empty()
            .with_pointer(true)
            .with_battery(self.model.has_battery)
    }

    fn refresh(&mut self) -> CoreResult<()> {
        let profile = self.read(&READ_PROFILE)?;
        if let Some(version) = decode_firmware(&profile) {
            self.info.firmware_version = Some(version);
        }
        Ok(())
    }

    fn as_pointer(&self) -> Option<&dyn PointerDevice> {
        Some(self)
    }

    fn as_pointer_mut(&mut self) -> Option<&mut dyn PointerDevice> {
        Some(self)
    }

    fn as_battery(&self) -> Option<&dyn BatteryMonitor> {
        self.model
            .has_battery
            .then_some(self as &dyn BatteryMonitor)
    }

    fn as_battery_mut(&mut self) -> Option<&mut dyn BatteryMonitor> {
        self.model
            .has_battery
            .then_some(self as &mut dyn BatteryMonitor)
    }
}

impl<T: HidTransport> BatteryMonitor for AsusDevice<T> {
    fn read_battery(&mut self) -> CoreResult<BatteryStatus> {
        let reply = self.read(&READ_BATTERY)?;
        let percent = (reply[4] <= 100).then_some(reply[4]);
        let state = if reply[9] > 0 {
            ChargingState::Charging
        } else {
            ChargingState::Discharging
        };
        Ok(BatteryStatus::new(percent, None, state, true))
    }
}

impl<T: HidTransport> PointerDevice for AsusDevice<T> {
    fn pointer_capabilities(&self) -> PointerCapabilities {
        let model = &self.model;
        let mut caps =
            PointerCapabilities::new(model.dpi_min, model.dpi_max, model.dpi_step, model.stages)
                .with_polling_rates(supported_rates())
                .with_angle_snapping(true);
        if model.has_debounce {
            let (min, max) = DEBOUNCE_RANGE_MS;
            caps = caps.with_debounce_range_ms(min, max);
        }
        if model.has_lift_off {
            caps = caps.with_lods(vec![LiftOffDistance::Low, LiftOffDistance::High]);
        }
        if model.has_sleep_and_angle {
            caps = caps
                .with_sleep_options_s(sleep_options_s())
                .with_angle_tuning_range(-MAX_ANGLE_DEG, MAX_ANGLE_DEG);
        }
        caps
    }

    fn read_pointer_state(&mut self) -> CoreResult<PointerSnapshot> {
        let model = self.model;
        let settings = self.read(&READ_SETTINGS)?;
        let active = self.read_active_stage()?;
        let stages = self.read_stages(&settings)?;
        let rate = decode_polling_rate(settings[model.reply_offset(Field::PollingRate)])?;
        let mut state = PointerSnapshot::new(active, stages, rate)
            .with_angle_snapping(settings[model.reply_offset(Field::AngleSnapping)] == 1);
        if model.has_debounce
            && let Some(ms) = decode_debounce(settings[model.reply_offset(Field::Debounce)])
        {
            state = state.with_debounce_ms(DebounceMs::new(ms));
        }
        if model.has_lift_off {
            match self.read(&READ_LIFT_OFF).map(|reply| reply[7]) {
                Ok(0) => state = state.with_lod(LiftOffDistance::Low),
                Ok(1) => state = state.with_lod(LiftOffDistance::High),
                _ => {}
            }
        }
        if model.has_sleep_and_angle {
            let at = model.reply_offset(Field::AngleTuning);
            let degrees = i16::from_le_bytes([settings[at], settings[at + 1]]);
            if let Ok(degrees) = i8::try_from(degrees) {
                state = state.with_angle_tuning_deg(degrees);
            }
            if let Ok(power) = self.read(&READ_BATTERY)
                && let Some(seconds) = decode_sleep(power[5])
            {
                state = state.with_sleep_timeout_s(seconds);
            }
        }
        Ok(state)
    }

    fn set_dpi_stages(&mut self, stages: &[DpiStage], active_ix: u8) -> CoreResult<()> {
        self.pointer_capabilities()
            .validate_dpi_stages(stages, active_ix)?;
        if stages.len() != usize::from(self.model.stages) {
            return Err(CoreError::UnsupportedCapability("dpi_stage_count"));
        }
        let settings = self.read(&READ_SETTINGS)?;
        let current = self.read_stages(&settings)?;
        let mut writes = Vec::new();
        for ((ix, wanted), known) in (0u8..).zip(stages).zip(&current) {
            if wanted.x == known.x && known.y.is_none() {
                continue;
            }
            let mut value = self.model.encode_dpi(wanted.x)?.to_vec();
            // The colour travels in the same command; leaving it out would turn the light off.
            if let Some(color) = known.indicator_color {
                value.extend([color.r, color.g, color.b]);
            }
            writes.push((ix, value));
        }
        for (ix, value) in writes {
            self.write_field(ix, &value)?;
        }
        self.write_field(ACTIVE_STAGE_FIELD, &[active_ix + 1])?;
        self.save()
    }

    fn set_active_dpi_stage(&mut self, stage_ix: u8) -> CoreResult<()> {
        self.check_stage(stage_ix)?;
        self.write_field(ACTIVE_STAGE_FIELD, &[stage_ix + 1])?;
        self.save()
    }

    fn set_polling_rate(&mut self, rate: PollingRateHz) -> CoreResult<()> {
        let index = encode_polling_rate(rate)?;
        self.write_field(self.model.write_field(Field::PollingRate), &[index])?;
        self.save()
    }

    fn set_lod(&mut self, lod: LiftOffDistance) -> CoreResult<()> {
        self.pointer_capabilities().validate_lod(lod)?;
        let mut request = SET_LIFT_OFF;
        request[5] = u8::from(lod == LiftOffDistance::High);
        self.exchange(&request, 2, false)?;
        self.save()
    }

    fn set_debounce_ms(&mut self, debounce: DebounceMs) -> CoreResult<()> {
        self.pointer_capabilities().validate_debounce(debounce)?;
        let raw = encode_debounce(debounce.value())?;
        self.write_field(self.model.write_field(Field::Debounce), &[raw])?;
        self.save()
    }

    fn set_angle_snapping(&mut self, enabled: bool) -> CoreResult<()> {
        let field = self.model.write_field(Field::AngleSnapping);
        self.write_field(field, &[u8::from(enabled)])?;
        self.save()
    }
    fn set_sleep_timeout(&mut self, seconds: u16) -> CoreResult<()> {
        self.pointer_capabilities()
            .validate_sleep_timeout(seconds)?;
        let code = encode_sleep(seconds)?;
        // One command carries the whole power page, so the other values go back unchanged.
        let power = self.read(&READ_BATTERY)?;
        let (warning, battery_type, charge_effect) = (power[6], power[10], power[11]);
        if warning > 100 || battery_type > 1 || charge_effect > 1 {
            return Err(CoreError::Protocol(
                "the ASUS mouse reports unknown power settings".to_owned(),
            ));
        }
        let request = [
            SET_POWER[0],
            SET_POWER[1],
            0,
            0,
            code,
            0,
            warning,
            battery_type,
            charge_effect,
        ];
        self.exchange(&request, 2, false)?;
        self.save()
    }

    fn set_angle_tuning(&mut self, degrees: i8) -> CoreResult<()> {
        self.pointer_capabilities().validate_angle_tuning(degrees)?;
        self.write_field(ANGLE_TUNING_FIELD, &i16::from(degrees).to_le_bytes())?;
        self.save()
    }
}
