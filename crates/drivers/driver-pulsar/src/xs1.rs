//! Pulsar XS-1 mice (X3 family, X2A v3 and the 8K dongles): unnumbered 64-byte feature reports.
//!
//! See `docs/protocols/pulsar-hid.md`. The report rate is read-only here, because no reference
//! project has a tested command that changes it.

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
use agnoperiph_transport::{
    FixedReportValidator, GuardedTransport, HidTransport, PacketSink, ReportKind,
};

use crate::protocol::{
    PULSAR_VID, PULSAR_XS1_PACKET_LEN, PULSAR_XS1_USAGE_ID, PULSAR_XS1_USAGE_PAGE, xs1_checksum,
    xs1_encode_request,
};

pub const DRIVER_ID: &str = "pulsar-xs1";

/// `hidapi` needs the report id (`0x00`) in front of the packet.
const BUFFER_LEN: usize = PULSAR_XS1_PACKET_LEN + 1;
const ATTEMPTS: usize = 5;
const REPLY_DELAY: Duration = if cfg!(test) {
    Duration::ZERO
} else {
    Duration::from_millis(25)
};

const PRODUCTS: &[(u16, &str, ConnectionKind)] = &[
    (0x3404, "Pulsar X2A v3", ConnectionKind::WiredUsb),
    (0x3409, "Pulsar X3", ConnectionKind::WiredUsb),
    (0x3410, "Pulsar X3", ConnectionKind::WiredUsb),
    (0x5402, "Pulsar X3 M", ConnectionKind::WirelessDongle24Ghz),
    (
        0x5403,
        "Pulsar Mouse (8K Dongle)",
        ConnectionKind::WirelessDongle24Ghz,
    ),
    (
        0x5406,
        "Pulsar CrazyLight (8K Dongle)",
        ConnectionKind::WirelessDongle24Ghz,
    ),
];

/// A setting as `[group, command, length]`. The read form has the top bit of the command set.
type Register = [u8; 3];
const VERSION: Register = [0x01, 0x07, 0x04];
const DEBOUNCE: Register = [0x04, 0x03, 0x03];
const DPI: Register = [0x05, 0x02, 0x05];
const LIFT_OFF: Register = [0x07, 0x02, 0x03];
const RIPPLE_CONTROL: Register = [0x07, 0x03, 0x02];
const ANGLE_SNAPPING: Register = [0x07, 0x04, 0x02];
const MOTION_SYNC: Register = [0x07, 0x05, 0x02];
const BATTERY: Register = [0x08, 0x01, 0x01];
const POLLING_RATE: Register = [0x08, 0x05, 0x03];

const WRITABLE: &[Register] = &[
    DEBOUNCE,
    DPI,
    LIFT_OFF,
    RIPPLE_CONTROL,
    ANGLE_SNAPPING,
    MOTION_SYNC,
];

/// First value byte of a reply packet.
const VALUE: usize = 7;

pub fn driver_descriptor() -> DriverDescriptor {
    let rules = PRODUCTS
        .iter()
        .map(|&(pid, name, connection)| {
            DeviceMatchRule::new(PULSAR_VID, connection, name)
                .with_pid(pid)
                .with_usage_page(PULSAR_XS1_USAGE_PAGE)
                .with_usage_id(PULSAR_XS1_USAGE_ID)
        })
        .collect();
    DriverDescriptor::new(DRIVER_ID, VendorKind::Pulsar, rules)
}

fn verify_outgoing(kind: ReportKind, report: &[u8]) -> Result<(), String> {
    let packet = &report[1..];
    if kind != ReportKind::Feature {
        return Err(format!("Pulsar XS-1 requires feature reports, got {kind}"));
    }
    if packet[62..] != xs1_checksum(packet).to_le_bytes() {
        return Err("Pulsar XS-1 checksum mismatch".to_owned());
    }
    let register = [packet[1], packet[2], packet[3]];
    if packet[2] & 0x80 != 0 || WRITABLE.contains(&register) {
        Ok(())
    } else {
        Err(format!("blocked Pulsar XS-1 write {register:02X?}"))
    }
}

pub struct PulsarXs1Device<T: HidTransport> {
    transport: GuardedTransport<T>,
    info: DeviceInfo,
}

impl<T: HidTransport> fmt::Debug for PulsarXs1Device<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PulsarXs1Device")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl<T: HidTransport> PulsarXs1Device<T> {
    pub fn open(
        transport: T,
        dry_run: bool,
        sink: Option<Arc<dyn PacketSink>>,
    ) -> CoreResult<Self> {
        let desc = transport.descriptor().clone();
        let (_, name, connection) = PRODUCTS
            .iter()
            .copied()
            .find(|(pid, ..)| desc.vid == PULSAR_VID && *pid == desc.pid)
            .ok_or_else(|| {
                CoreError::Validation(format!(
                    "unsupported Pulsar XS-1 interface {:04X}:{:04X}",
                    desc.vid, desc.pid
                ))
            })?;
        let validator =
            FixedReportValidator::new(vec![BUFFER_LEN], vec![0x00]).with_checksum(verify_outgoing);
        let mut transport = GuardedTransport::new(transport)
            .with_validator(Arc::new(validator))
            .with_dry_run(dry_run);
        if let Some(sink) = sink {
            transport = transport.with_sink(sink);
        }
        let id = DeviceId::new(format!(
            "pulsar-xs1:{:04X}:{:04X}:{}",
            desc.vid,
            desc.pid,
            desc.serial_number.as_deref().unwrap_or(&desc.path)
        ));
        let mut info =
            DeviceInfo::new(id, VendorKind::Pulsar, name, connection, desc.vid, desc.pid);
        if let Some(serial) = desc.serial_number {
            info = info.with_serial_number(serial);
        }
        let mut device = Self { transport, info };
        device.refresh()?;
        Ok(device)
    }

    pub const fn transport(&self) -> &GuardedTransport<T> {
        &self.transport
    }

    fn encode(command: &[u8]) -> [u8; BUFFER_LEN] {
        let mut report = [0u8; BUFFER_LEN];
        report[1..].copy_from_slice(&xs1_encode_request(command));
        report
    }

    fn read(&mut self, register: Register) -> CoreResult<[u8; PULSAR_XS1_PACKET_LEN]> {
        let [group, command, length] = register;
        let report = Self::encode(&[group, command | 0x80, length]);
        for _ in 0..ATTEMPTS {
            self.transport.send_query_feature_report(&report)?;
            thread::sleep(REPLY_DELAY);
            let mut buf = [0u8; BUFFER_LEN];
            let len = self.transport.get_feature_report(&mut buf)?;
            if len == BUFFER_LEN && buf.iter().any(|&byte| byte != 0) {
                let mut packet = [0u8; PULSAR_XS1_PACKET_LEN];
                packet.copy_from_slice(&buf[1..]);
                return Ok(packet);
            }
        }
        Err(CoreError::NotConnected(
            "the Pulsar XS-1 mouse did not answer".to_owned(),
        ))
    }

    /// Writes a register and reads it back, because the mouse does not acknowledge writes.
    fn write(&mut self, register: Register, value: &[u8]) -> CoreResult<()> {
        let mut command = register.to_vec();
        command.extend([0x00, 0x00, 0x01]);
        command.extend_from_slice(value);
        self.transport
            .send_feature_report(&Self::encode(&command))?;
        if self.transport.is_dry_run() {
            return Ok(());
        }
        thread::sleep(REPLY_DELAY);
        let kept = self.read(register)?;
        if kept[VALUE..].starts_with(value) {
            Ok(())
        } else {
            Err(CoreError::Protocol(
                "the Pulsar XS-1 mouse did not keep the new setting".to_owned(),
            ))
        }
    }
}

fn decode_polling_rate(raw: u8) -> CoreResult<PollingRateHz> {
    Ok(match raw {
        240 => PollingRateHz::Hz125,
        120 => PollingRateHz::Hz250,
        60 => PollingRateHz::Hz500,
        30 => PollingRateHz::Hz1000,
        15 => PollingRateHz::Hz2000,
        8 => PollingRateHz::Hz4000,
        4 => PollingRateHz::Hz8000,
        _ => {
            return Err(CoreError::Protocol(format!(
                "unknown Pulsar XS-1 polling value {raw}"
            )));
        }
    })
}

impl<T: HidTransport> Peripheral for PulsarXs1Device<T> {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::empty().with_pointer(true).with_battery(true)
    }

    fn refresh(&mut self) -> CoreResult<()> {
        let reply = self.read(VERSION)?;
        self.info.firmware_version = Some(format!("{:02x}.{:02x}", reply[7], reply[6]));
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

impl<T: HidTransport> BatteryMonitor for PulsarXs1Device<T> {
    fn read_battery(&mut self) -> CoreResult<BatteryStatus> {
        let percent = Some(self.read(BATTERY)?[6]).filter(|&p| p <= 100);
        Ok(BatteryStatus::new(
            percent,
            None,
            ChargingState::Unknown,
            true,
        ))
    }
}

impl<T: HidTransport> PointerDevice for PulsarXs1Device<T> {
    fn pointer_capabilities(&self) -> PointerCapabilities {
        PointerCapabilities::new(50, 26_000, 50, 1)
            .with_lods(vec![
                LiftOffDistance::Low,
                LiftOffDistance::Medium,
                LiftOffDistance::High,
            ])
            .with_debounce_range_ms(0, 15)
            .with_motion_sync(true)
            .with_angle_snapping(true)
            .with_ripple_control(true)
    }

    fn read_pointer_state(&mut self) -> CoreResult<PointerSnapshot> {
        let dpi = self.read(DPI)?;
        let dpi = u32::from(u16::from_le_bytes([dpi[VALUE], dpi[VALUE + 1]]));
        let rate = decode_polling_rate(self.read(POLLING_RATE)?[VALUE])?;
        let only_stage = DpiStage::new(0, DpiValue::new(dpi)?);
        let mut state = PointerSnapshot::new(0, vec![only_stage], rate)
            .with_debounce_ms(DebounceMs::new(self.read(DEBOUNCE)?[VALUE]))
            .with_motion_sync(self.read(MOTION_SYNC)?[VALUE] == 1)
            .with_angle_snapping(self.read(ANGLE_SNAPPING)?[VALUE] == 1)
            .with_ripple_control(self.read(RIPPLE_CONTROL)?[VALUE] == 1);
        match self.read(LIFT_OFF)?[VALUE + 1] {
            0x07 => state = state.with_lod(LiftOffDistance::Low),
            0x0A => state = state.with_lod(LiftOffDistance::Medium),
            0x14 => state = state.with_lod(LiftOffDistance::High),
            _ => {}
        }
        Ok(state)
    }

    fn set_dpi_stages(&mut self, stages: &[DpiStage], active_ix: u8) -> CoreResult<()> {
        self.pointer_capabilities()
            .validate_dpi_stages(stages, active_ix)?;
        let dpi = u16::try_from(stages[0].x.value()).unwrap_or(u16::MAX);
        let [low, high] = dpi.to_le_bytes();
        self.write(DPI, &[low, high, low, high])
    }

    fn set_active_dpi_stage(&mut self, stage_ix: u8) -> CoreResult<()> {
        if stage_ix == 0 {
            Ok(())
        } else {
            Err(CoreError::UnsupportedCapability("dpi_stages"))
        }
    }

    fn set_polling_rate(&mut self, _rate: PollingRateHz) -> CoreResult<()> {
        Err(CoreError::UnsupportedCapability("polling_rate"))
    }

    fn set_lod(&mut self, lod: LiftOffDistance) -> CoreResult<()> {
        self.pointer_capabilities().validate_lod(lod)?;
        let code = match lod {
            LiftOffDistance::Low => 0x07,
            LiftOffDistance::Medium => 0x0A,
            _ => 0x14,
        };
        self.write(LIFT_OFF, &[0x02, code])
    }

    fn set_debounce_ms(&mut self, debounce: DebounceMs) -> CoreResult<()> {
        self.pointer_capabilities().validate_debounce(debounce)?;
        self.write(DEBOUNCE, &[debounce.value()])
    }

    fn set_motion_sync(&mut self, enabled: bool) -> CoreResult<()> {
        self.write(MOTION_SYNC, &[u8::from(enabled)])
    }

    fn set_angle_snapping(&mut self, enabled: bool) -> CoreResult<()> {
        self.write(ANGLE_SNAPPING, &[u8::from(enabled)])
    }

    fn set_ripple_control(&mut self, enabled: bool) -> CoreResult<()> {
        self.write(RIPPLE_CONTROL, &[u8::from(enabled)])
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use agnoperiph_transport::conformance::{call_every_setter, check_pointer_round_trip};
    use agnoperiph_transport::{
        HidDeviceDescriptor, VirtualFirmware, VirtualHidDevice, VirtualReply,
    };

    struct Xs1Firmware {
        registers: BTreeMap<[u8; 2], Vec<u8>>,
        is_silent: bool,
    }

    impl VirtualFirmware for Xs1Firmware {
        fn handle(&mut self, _kind: ReportKind, report: &[u8]) -> Vec<VirtualReply> {
            if self.is_silent {
                return vec![VirtualReply::Feature(vec![0; BUFFER_LEN])];
            }
            let packet = &report[1..];
            let key = [packet[1], packet[2] & 0x7F];
            let value = self.registers.get_mut(&key).unwrap();
            if packet[2] & 0x80 == 0 {
                let len = value.len();
                value.copy_from_slice(&packet[VALUE - 1..VALUE - 1 + len]);
            }
            let mut reply = report.to_vec();
            reply[VALUE..VALUE + value.len()].copy_from_slice(value);
            vec![VirtualReply::Feature(reply)]
        }
    }

    fn virtual_mouse(pid: u16) -> VirtualHidDevice<Xs1Firmware> {
        // Each value starts at packet byte 6; the settings themselves start at byte 7.
        let registers = BTreeMap::from([
            ([0x01, 0x07], vec![0x12, 0x01]),
            ([0x04, 0x03], vec![1, 3]),
            ([0x05, 0x02], vec![1, 0x40, 0x06, 0x40, 0x06]),
            ([0x07, 0x02], vec![1, 2, 0x0A]),
            ([0x07, 0x03], vec![1, 0]),
            ([0x07, 0x04], vec![1, 0]),
            ([0x07, 0x05], vec![1, 0]),
            ([0x08, 0x01], vec![92]),
            ([0x08, 0x05], vec![1, 30]),
        ]);
        VirtualHidDevice::new(
            HidDeviceDescriptor::new(PULSAR_VID, pid, 0xFFFF, 1, 2, "virtual://xs1"),
            Xs1Firmware {
                registers,
                is_silent: false,
            },
        )
    }

    #[test]
    fn every_catalogued_mouse_keeps_what_the_driver_writes() {
        for &(pid, ..) in PRODUCTS {
            let mut device = PulsarXs1Device::open(virtual_mouse(pid), false, None).unwrap();
            assert_eq!(device.info().firmware_version.as_deref(), Some("01.12"));
            assert_eq!(device.read_battery().unwrap().percentage, Some(92));
            check_pointer_round_trip(&mut device);
        }
    }

    #[test]
    fn a_silent_mouse_is_not_connected_and_a_dry_run_sends_no_write() {
        let mut mouse = virtual_mouse(0x5402);
        mouse.firmware_mut().is_silent = true;
        let err = PulsarXs1Device::open(mouse, false, None).unwrap_err();
        assert!(matches!(err, CoreError::NotConnected(_)), "{err}");

        let mut device = PulsarXs1Device::open(virtual_mouse(0x5402), true, None).unwrap();
        let state = device.read_pointer_state().unwrap();
        call_every_setter(&mut device, &state).unwrap();
        let sent = device.transport().inner().sent_reports();
        assert!(sent.iter().all(|report| report.bytes[3] & 0x80 != 0));
    }
}
