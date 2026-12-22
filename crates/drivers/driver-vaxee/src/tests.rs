use std::collections::BTreeMap;

use super::*;
use agnoperiph_transport::conformance::{call_every_setter, check_pointer_round_trip};
use agnoperiph_transport::{
    HidDeviceDescriptor, PacketValidator, ReportKind, VirtualFirmware, VirtualHidDevice,
    VirtualReply,
};

struct VaxeeFirmware {
    values: BTreeMap<u8, Vec<u8>>,
    stages: [u16; 4],
    /// Answers the previous request this many times before the current one.
    lagging_replies: usize,
    last_reply: Vec<u8>,
    is_silent: bool,
}

impl VaxeeFirmware {
    fn new(tracking: &[u8]) -> Self {
        let values = BTreeMap::from([
            (cmd::FIRMWARE, vec![0x07, 0x01]),
            (cmd::ACTIVE_STAGE, vec![2]),
            (cmd::DEBOUNCE, vec![1]),
            (cmd::POLLING_RATE, vec![2]),
            (cmd::TRACKING, tracking.to_vec()),
            (cmd::LIFT_OFF, vec![1]),
            (cmd::MOUSE_PID, vec![0x12, 0x10]),
            (cmd::BATTERY, vec![7]),
            (cmd::CHARGING, vec![0]),
        ]);
        Self {
            values,
            stages: [400, 800, 1600, 3200],
            lagging_replies: 0,
            last_reply: vec![0; REPORT_LEN],
            is_silent: false,
        }
    }
}

impl VirtualFirmware for VaxeeFirmware {
    fn handle(&mut self, report_kind: ReportKind, report: &[u8]) -> Vec<VirtualReply> {
        assert_eq!(report_kind, ReportKind::Feature);
        assert_eq!(report[..2], [0x0E, 0xA5]);
        let (command, len) = (report[2], usize::from(report[4]));
        let data = &report[5..5 + len];
        let mut reply = vec![0x0E, 0xA5, command];
        if report[3] == kind::WRITE {
            if command == cmd::DPI_VALUE {
                self.stages[usize::from(data[0] - 1)] = u16::from_le_bytes([data[1], data[2]]);
            } else {
                let stored = self.values.get_mut(&command).unwrap();
                assert_eq!(stored.len(), len, "wrong length for 0x{command:02X}");
                stored.copy_from_slice(data);
            }
            reply.extend([kind::WRITE_ACK, 1, 1]);
        } else {
            let value = if command == cmd::DPI_VALUE {
                let [low, high] = self.stages[usize::from(data[0] - 1)].to_le_bytes();
                vec![data[0], low, high]
            } else {
                self.values[&command].clone()
            };
            reply.extend([kind::READ, u8::try_from(value.len()).unwrap()]);
            reply.extend(value);
        }
        reply.resize(REPORT_LEN, 0);
        if self.is_silent {
            return vec![VirtualReply::Feature(vec![0; REPORT_LEN])];
        }
        let previous = std::mem::replace(&mut self.last_reply, reply.clone());
        if self.lagging_replies > 0 {
            self.lagging_replies -= 1;
            self.last_reply = vec![0; REPORT_LEN];
            return vec![VirtualReply::Feature(previous)];
        }
        vec![VirtualReply::Feature(reply)]
    }
}

fn virtual_mouse(pid: u16, tracking: &[u8]) -> VirtualHidDevice<VaxeeFirmware> {
    let path = format!("virtual://vaxee/{pid:04X}");
    VirtualHidDevice::new(
        HidDeviceDescriptor::new(VAXEE_VID, pid, USAGE_PAGE, USAGE_ID, 1, path),
        VaxeeFirmware::new(tracking),
    )
}

#[test]
fn every_catalogued_mouse_keeps_what_the_driver_writes() {
    let mice = MICE.iter().map(|(pid, _)| pid);
    for &pid in RECEIVER_PIDS.iter().chain(mice) {
        let tracking: &[u8] = if TWO_BYTE_TRACKING_PIDS.contains(&pid) {
            &[1, 0]
        } else {
            &[1]
        };
        let mut device = VaxeeDevice::open(virtual_mouse(pid, tracking), false, None).unwrap();
        assert_eq!(device.info().model_name, "VAXEE XE V2 Wireless");
        assert_eq!(device.info().firmware_version.as_deref(), Some("107"));
        assert_eq!(device.read_battery().unwrap().percentage, Some(35));
        check_pointer_round_trip(&mut device);
    }
}

/// Replies measured on a real mouse, from `docs/vaxee-testing.md` in OpenMouse mouse-protocol.
#[test]
fn measured_replies_decode() {
    let dpi = [0x0E, 0xA5, 0x04, 0x01, 0x03, 0x01, 0x90, 0x01];
    let data = decode_reply(&dpi, cmd::DPI_VALUE, kind::READ).unwrap();
    assert_eq!(u16::from_le_bytes([data[1], data[2]]), 400);
    let polling = [0x0E, 0xA5, 0x07, 0x01, 0x01, 0x02];
    let data = decode_reply(&polling, cmd::POLLING_RATE, kind::READ).unwrap();
    assert_eq!(decode_polling_rate(data[0]).unwrap(), PollingRateHz::Hz1000);
    let battery = [0x0E, 0xA5, 0x0B, 0x01, 0x01, 0x07];
    let data = decode_reply(&battery, cmd::BATTERY, kind::READ).unwrap();
    assert_eq!(data[0] * 5, 35);
}

#[test]
fn a_late_reply_is_retried_and_a_silent_mouse_is_not_connected() {
    let mut mouse = virtual_mouse(0x1002, &[1]);
    mouse.firmware_mut().lagging_replies = 2;
    assert!(VaxeeDevice::open(mouse, false, None).is_ok());

    let mut mouse = virtual_mouse(0x1002, &[1]);
    mouse.firmware_mut().is_silent = true;
    let err = VaxeeDevice::open(mouse, false, None).unwrap_err();
    assert!(matches!(err, CoreError::NotConnected(_)), "{err}");
}

#[test]
fn standard_tracking_refuses_rates_above_1000_hz() {
    let mut device = VaxeeDevice::open(virtual_mouse(0x1002, &[2]), false, None).unwrap();
    assert!(device.set_polling_rate(PollingRateHz::Hz4000).is_err());
    assert_eq!(
        device.read_pointer_state().unwrap().polling_rate,
        PollingRateHz::Hz1000
    );
}

#[test]
fn dry_run_logs_writes_without_sending_them() {
    let mut device = VaxeeDevice::open(virtual_mouse(0x1002, &[1]), true, None).unwrap();
    let state = device.read_pointer_state().unwrap();
    call_every_setter(&mut device, &state).unwrap();
    let sent = device.transport().inner().sent_reports();
    assert!(sent.iter().all(|report| report.bytes[3] == kind::READ));
}

#[test]
fn unknown_writes_are_blocked_before_the_wire() {
    for command in [cmd::FIRMWARE, cmd::MOUSE_PID, 0x03, 0x14, 0x20] {
        let report = encode_request(command, kind::WRITE, 1, &[0]).unwrap();
        assert!(
            validator()
                .validate_outgoing(ReportKind::Feature, &report)
                .is_err()
        );
    }
}
