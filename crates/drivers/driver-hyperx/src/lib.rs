//! HyperX Pulsefire Haste 2 S and Haste 2 Wireless mouse driver.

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
    CoreResult, DeviceId, DeviceInfo, DeviceMatchRule, DpiStage, DriverDescriptor, LiftOffDistance,
    Peripheral, PointerCapabilities, PointerDevice, PointerSnapshot, PollingRateHz, VendorKind,
};
use agnoperiph_transport::{GuardedTransport, HidTransport, PacketSink, ReadMatch};

use crate::protocol::{
    DPI_MAX, DPI_MIN, DPI_STEP, DpiTable, HYPERX_VID, HyperxProduct, MAX_ANGLE_DEG, MAX_STAGES,
    PRODUCTS, REPORT_LEN, SensorSettings, cmd, decode_firmware, encode_command, lookup_product,
    match_ack, match_reply, supported_rates, validator,
};

pub const DRIVER_ID: &str = "hyperx-universal";

const READ_TIMEOUT: Duration = Duration::from_millis(1000);
const ACK_TIMEOUT: Duration = Duration::from_millis(120);
const MAX_READ_ATTEMPTS: usize = 64;
const CONFIRM_ATTEMPTS: usize = 4;
/// The mouse drops commands that follow each other faster than this.
const SEND_INTERVAL: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_millis(15)
};
const SETTLE_DELAY: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_millis(30)
};

pub fn driver_descriptor() -> DriverDescriptor {
    let rules = PRODUCTS
        .iter()
        .map(|product| {
            DeviceMatchRule::new(HYPERX_VID, product.connection, product.name)
                .with_pid(product.pid)
                .with_usage_page(product.usage_page)
                .with_usage_id(product.usage_id)
        })
        .collect();
    DriverDescriptor::new(DRIVER_ID, VendorKind::HyperX, rules)
}

pub struct HyperxDevice<T: HidTransport> {
    transport: GuardedTransport<T>,
    product: HyperxProduct,
    info: DeviceInfo,
}

impl<T: HidTransport> fmt::Debug for HyperxDevice<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HyperxDevice")
            .field("product", &self.product)
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl<T: HidTransport> HyperxDevice<T> {
    pub fn open(
        transport: T,
        dry_run: bool,
        sink: Option<Arc<dyn PacketSink>>,
    ) -> CoreResult<Self> {
        let desc = transport.descriptor().clone();
        let product = lookup_product(desc.pid)
            .filter(|_| desc.vid == HYPERX_VID)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "unsupported HyperX interface {:04X}:{:04X}",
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
            "hyperx:{:04X}:{:04X}:{}",
            desc.vid,
            desc.pid,
            desc.serial_number.as_deref().unwrap_or(&desc.path)
        ));
        let mut info = DeviceInfo::new(
            id,
            VendorKind::HyperX,
            product.name,
            product.connection,
            desc.vid,
            desc.pid,
        );
        if let Some(serial) = desc.serial_number {
            info = info.with_serial_number(serial);
        }
        let mut device = Self {
            transport,
            product,
            info,
        };
        if product.connection == ConnectionKind::WirelessDongle24Ghz
            && device.read(cmd::CONNECTION, &[])?[0] != 1
        {
            return Err(CoreError::NotConnected(
                "the receiver has no awake mouse".to_owned(),
            ));
        }
        device.refresh()?;
        Ok(device)
    }

    pub const fn transport(&self) -> &GuardedTransport<T> {
        &self.transport
    }

    fn read(&mut self, command: [u8; 2], payload: &[u8]) -> CoreResult<Vec<u8>> {
        thread::sleep(SEND_INTERVAL);
        let _ = self.transport.drain_input_reports();
        self.transport
            .send_query_output_report(&encode_command(command, payload))?;
        let mut buf = [0u8; REPORT_LEN];
        let matched = self.transport.try_read_matching_input(
            &mut buf,
            READ_TIMEOUT,
            MAX_READ_ATTEMPTS,
            |frame| -> CoreResult<Option<Vec<u8>>> { Ok(match_reply(frame, command)) },
        )?;
        match matched {
            ReadMatch::Matched(payload) => Ok(payload),
            ReadMatch::TimedOut | ReadMatch::WindowExhausted => {
                Err(CoreError::NotConnected(format!(
                    "the mouse did not answer HyperX command 0x{:02X}",
                    command[0]
                )))
            }
        }
    }

    /// Sends a write. A refusal is an error; a missing acknowledgement is not, because the
    /// Haste 2 Wireless often sends none. Callers read the setting back instead.
    fn write(&mut self, command: [u8; 2], payload: &[u8]) -> CoreResult<()> {
        thread::sleep(SEND_INTERVAL);
        let report = encode_command(command, payload);
        if self.transport.is_dry_run() {
            self.transport.send_output_report(&report)?;
            return Ok(());
        }
        let _ = self.transport.drain_input_reports();
        self.transport.send_output_report(&report)?;
        let mut buf = [0u8; REPORT_LEN];
        let matched = self.transport.try_read_matching_input(
            &mut buf,
            ACK_TIMEOUT,
            MAX_READ_ATTEMPTS,
            |frame| -> CoreResult<Option<u8>> { Ok(match_ack(frame, command)) },
        )?;
        match matched {
            ReadMatch::Matched(0) | ReadMatch::TimedOut | ReadMatch::WindowExhausted => Ok(()),
            ReadMatch::Matched(status) => Err(CoreError::Protocol(format!(
                "the mouse refused HyperX command 0x{:02X} with status 0x{status:02X}",
                command[0]
            ))),
        }
    }

    fn read_table(&mut self) -> CoreResult<DpiTable> {
        DpiTable::decode(&self.read(cmd::READ_DPI, &[0])?)
    }

    fn write_table(&mut self, table: &DpiTable) -> CoreResult<()> {
        self.write(cmd::WRITE_DPI, &table.encode()?)?;
        self.confirm("DPI table", |this| Ok(this.read_table()? == *table))
    }

    fn read_sensor(&mut self) -> CoreResult<SensorSettings> {
        SensorSettings::decode(&self.read(cmd::READ_SENSOR, &[0])?)
    }

    fn write_sensor(&mut self, changes: &[(usize, u8)]) -> CoreResult<()> {
        let mut sensor = self.read_sensor()?;
        for &(field, value) in changes {
            sensor.0[field] = value;
        }
        self.write(cmd::WRITE_SENSOR, &sensor.encode())?;
        self.confirm("sensor settings", |this| Ok(this.read_sensor()? == sensor))
    }

    fn confirm(
        &mut self,
        what: &str,
        mut is_kept: impl FnMut(&mut Self) -> CoreResult<bool>,
    ) -> CoreResult<()> {
        if self.transport.is_dry_run() {
            return Ok(());
        }
        for _ in 0..CONFIRM_ATTEMPTS {
            thread::sleep(SETTLE_DELAY);
            if is_kept(self)? {
                return Ok(());
            }
        }
        Err(CoreError::Protocol(format!(
            "the mouse did not keep the new {what}"
        )))
    }
}

impl<T: HidTransport> Peripheral for HyperxDevice<T> {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::empty().with_pointer(true).with_battery(true)
    }

    fn refresh(&mut self) -> CoreResult<()> {
        let payload = self.read(cmd::DEVICE_INFO, &[])?;
        if let Some(version) = decode_firmware(&payload) {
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
        Some(self)
    }

    fn as_battery_mut(&mut self) -> Option<&mut dyn BatteryMonitor> {
        Some(self)
    }
}

impl<T: HidTransport> BatteryMonitor for HyperxDevice<T> {
    fn read_battery(&mut self) -> CoreResult<BatteryStatus> {
        let payload = self.read(cmd::BATTERY, &[])?;
        let percent = (payload[0] <= 100).then_some(payload[0]);
        let state = match payload[1] {
            0 => ChargingState::Discharging,
            1 => ChargingState::Charging,
            2 => ChargingState::Full,
            _ => ChargingState::Unknown,
        };
        let millivolts = u16::from_le_bytes([payload[4], payload[5]]);
        let voltage = (millivolts > 0).then_some(millivolts);
        Ok(BatteryStatus::new(percent, voltage, state, true))
    }
}

impl<T: HidTransport> PointerDevice for HyperxDevice<T> {
    fn pointer_capabilities(&self) -> PointerCapabilities {
        PointerCapabilities::new(DPI_MIN, DPI_MAX, DPI_STEP, MAX_STAGES)
            .with_polling_rates(supported_rates())
            .with_lods(vec![LiftOffDistance::Low, LiftOffDistance::High])
            .with_angle_snapping(true)
            .with_angle_tuning_range(-MAX_ANGLE_DEG, MAX_ANGLE_DEG)
            .with_motion_sync(self.product.has_motion_sync)
    }

    fn read_pointer_state(&mut self) -> CoreResult<PointerSnapshot> {
        let table = self.read_table()?;
        let (stages, active) = table.stages()?;
        let mut state = PointerSnapshot::new(active, stages, table.rate);
        if let Ok(settings) = self.read_sensor() {
            let SensorSettings(sensor) = settings;
            state = state.with_angle_tuning_deg(settings.angle_deg());
            state = state.with_angle_snapping(sensor[SensorSettings::ANGLE_SNAPPING] != 0);
            match sensor[SensorSettings::LIFT_OFF] {
                0 => state = state.with_lod(LiftOffDistance::Low),
                2 => state = state.with_lod(LiftOffDistance::High),
                _ => {}
            }
            if self.product.has_motion_sync {
                state = state.with_motion_sync(sensor[SensorSettings::MOTION_SYNC] != 0);
            }
        }
        Ok(state)
    }

    fn set_dpi_stages(&mut self, stages: &[DpiStage], active_ix: u8) -> CoreResult<()> {
        self.pointer_capabilities()
            .validate_dpi_stages(stages, active_ix)?;
        let mut table = self.read_table()?;
        table.set_stages(stages, active_ix);
        self.write_table(&table)
    }

    fn set_active_dpi_stage(&mut self, stage_ix: u8) -> CoreResult<()> {
        let mut table = self.read_table()?;
        let slots = table.enabled_slots();
        let Some(&slot) = slots.get(usize::from(stage_ix)) else {
            return Err(CoreError::OutOfRange {
                field: "active_dpi_stage",
                actual: stage_ix.to_string(),
                expected: format!("0..{}", slots.len()),
            });
        };
        table.active_slot = slot;
        self.write_table(&table)
    }

    fn set_polling_rate(&mut self, rate: PollingRateHz) -> CoreResult<()> {
        self.pointer_capabilities().validate_polling_rate(rate)?;
        let mut table = self.read_table()?;
        table.rate = rate;
        self.write_table(&table)
    }

    fn set_lod(&mut self, lod: LiftOffDistance) -> CoreResult<()> {
        self.pointer_capabilities().validate_lod(lod)?;
        let code = if lod == LiftOffDistance::High { 2 } else { 0 };
        self.write_sensor(&[(SensorSettings::LIFT_OFF, code)])
    }

    fn set_angle_snapping(&mut self, enabled: bool) -> CoreResult<()> {
        self.write_sensor(&[(SensorSettings::ANGLE_SNAPPING, u8::from(enabled))])
    }

    fn set_angle_tuning(&mut self, degrees: i8) -> CoreResult<()> {
        self.pointer_capabilities().validate_angle_tuning(degrees)?;
        self.write_sensor(&[
            (SensorSettings::ANGLE, degrees.cast_unsigned()),
            (SensorSettings::HAS_ANGLE, u8::from(degrees != 0)),
        ])
    }

    fn set_motion_sync(&mut self, enabled: bool) -> CoreResult<()> {
        if !self.product.has_motion_sync {
            return Err(CoreError::UnsupportedCapability("motion_sync"));
        }
        self.write_sensor(&[(SensorSettings::MOTION_SYNC, u8::from(enabled))])
    }
}
