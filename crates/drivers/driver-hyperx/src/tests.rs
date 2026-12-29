use super::*;
use agnoperiph_transport::conformance::{call_every_setter, check_pointer_round_trip};
use agnoperiph_transport::{
    HidDeviceDescriptor, PacketValidator, ReportKind, VirtualFirmware, VirtualHidDevice,
    VirtualReply,
};

use crate::protocol::ACK_REPORT_ID;

struct HyperxFirmware {
    /// `[rate, mask, active, 5 × slot]`, as the read command returns it.
    table: Vec<u8>,
    sensor: [u8; 5],
    is_connected: bool,
    sends_acks: bool,
    write_status: u8,
}

impl HyperxFirmware {
    fn new() -> Self {
        let mut table = vec![0x08, 0b1_0110, 2];
        for (raw, color) in [(7u8, 1u8), (15, 2), (31, 3), (63, 4), (127, 5)] {
            table.extend([raw, 0, color, color, color]);
        }
        Self {
            table,
            sensor: [0, 0xFB, 1, 0, 0],
            is_connected: true,
            sends_acks: true,
            write_status: 0,
        }
    }
}

impl VirtualFirmware for HyperxFirmware {
    fn handle(&mut self, kind: ReportKind, report: &[u8]) -> Vec<VirtualReply> {
        assert_eq!((kind, report.len()), (ReportKind::Output, REPORT_LEN));
        let command = [report[0], report[1]];
        let payload = match command {
            cmd::DEVICE_INFO => {
                let mut info = vec![0; 48];
                (info[41], info[42]) = (0x23, 0x01);
                info
            }
            cmd::READ_DPI => self.table.clone(),
            cmd::READ_SENSOR => self.sensor.to_vec(),
            cmd::BATTERY => vec![58, 0, 0, 0, 0xA0, 0x0F, 0, 0, 10],
            cmd::CONNECTION => vec![u8::from(self.is_connected)],
            cmd::WRITE_DPI | cmd::WRITE_SENSOR => {
                assert_eq!(report[2..4], [1, 0], "writes go to the onboard slot");
                if self.write_status == 0 && command == cmd::WRITE_DPI {
                    self.table.copy_from_slice(&report[4..32]);
                } else if self.write_status == 0 {
                    self.sensor.copy_from_slice(&report[4..9]);
                }
                if !self.sends_acks {
                    return Vec::new();
                }
                let mut ack = vec![0; REPORT_LEN];
                ack[..2].copy_from_slice(&[ACK_REPORT_ID, 1]);
                ack[14..17].copy_from_slice(&[command[0], command[1], self.write_status]);
                return vec![VirtualReply::Input(ack)];
            }
            other => panic!("the driver sent {other:02X?}"),
        };
        let mut reply = vec![0; REPORT_LEN];
        reply[..2].copy_from_slice(&[command[0] + 1, command[1]]);
        reply[2..2 + payload.len()].copy_from_slice(&payload);
        vec![VirtualReply::Input(reply)]
    }
}

fn virtual_mouse(product: HyperxProduct) -> VirtualHidDevice<HyperxFirmware> {
    let path = format!("virtual://hyperx/{:04X}", product.pid);
    let desc = HidDeviceDescriptor::new(
        HYPERX_VID,
        product.pid,
        product.usage_page,
        product.usage_id,
        1,
        path,
    );
    let mut event = vec![0; REPORT_LEN];
    event[..3].copy_from_slice(&[0xFB, 1, 2]);
    VirtualHidDevice::new(desc, HyperxFirmware::new()).with_notification_noise(event)
}

#[test]
fn every_catalogued_mouse_keeps_what_the_driver_writes() {
    for &product in PRODUCTS {
        for sends_acks in [true, false] {
            let mut mouse = virtual_mouse(product);
            mouse.firmware_mut().sends_acks = sends_acks;
            let mut device = HyperxDevice::open(mouse, false, None).unwrap();
            assert_eq!(device.info().firmware_version.as_deref(), Some("0.1.2.3"));
            assert_eq!(device.read_battery().unwrap().percentage, Some(58));
            check_pointer_round_trip(&mut device);
            // The other sensor writes carry the angle along.
            device.set_angle_tuning(-5).unwrap();
            device.set_angle_snapping(true).unwrap();
            assert_eq!(
                device.transport().inner().firmware().sensor[1..3],
                [0xFB, 1]
            );
        }
    }
}

#[test]
fn a_stage_edit_keeps_disabled_slots_and_colours() {
    let mut device = HyperxDevice::open(virtual_mouse(PRODUCTS[0]), false, None).unwrap();
    let state = device.read_pointer_state().unwrap();
    let dpis: Vec<_> = state.dpi_stages.iter().map(|s| s.x.value()).collect();
    assert_eq!((dpis, state.active_dpi_stage), (vec![800, 1600, 6400], 1));
    let mut stages = state.dpi_stages;
    stages[2].x = agnoperiph_core::DpiValue::new(12_800).unwrap();
    device.set_dpi_stages(&stages, 2).unwrap();
    let table = &device.transport().inner().firmware().table;
    assert_eq!(table[1..3], [0b1_0110, 4]);
    assert_eq!(table[3..8], [7, 0, 1, 1, 1], "disabled slot 0");
    assert_eq!(table[23..28], [0xFF, 0, 5, 5, 5], "edited slot 4");
}

#[test]
fn a_refused_write_and_an_empty_receiver_are_errors() {
    let mut mouse = virtual_mouse(PRODUCTS[0]);
    mouse.firmware_mut().write_status = 5;
    let mut device = HyperxDevice::open(mouse, false, None).unwrap();
    assert!(device.set_polling_rate(PollingRateHz::Hz500).is_err());

    let mut mouse = virtual_mouse(PRODUCTS[1]);
    mouse.firmware_mut().is_connected = false;
    let err = HyperxDevice::open(mouse, false, None).unwrap_err();
    assert!(matches!(err, CoreError::NotConnected(_)), "{err}");
}

#[test]
fn dry_run_logs_writes_without_sending_them() {
    let mut device = HyperxDevice::open(virtual_mouse(PRODUCTS[0]), true, None).unwrap();
    let state = device.read_pointer_state().unwrap();
    call_every_setter(&mut device, &state).unwrap();
    for sent in device.transport().inner().sent_reports() {
        let command = [sent.bytes[0], sent.bytes[1]];
        assert!(command != cmd::WRITE_DPI && command != cmd::WRITE_SENSOR);
    }
}

#[test]
fn factory_reset_and_unknown_commands_are_blocked_before_the_wire() {
    for command in [[0x12, 0x01], [0x20, 0x05], [0x50, 0x01], [0x36, 0x03]] {
        let report = encode_command(command, &[]);
        assert!(
            validator()
                .validate_outgoing(ReportKind::Output, &report)
                .is_err()
        );
    }
}
