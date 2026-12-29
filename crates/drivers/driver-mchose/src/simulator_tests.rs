//! Driver checks against V2 and V3 firmware simulators written from `docs/protocols/mchose.md`.

use super::*;
use agnoperiph_transport::conformance::{
    call_every_setter, check_button_round_trip, check_pointer_round_trip,
};
use agnoperiph_transport::{ReportKind, VirtualFirmware, VirtualHidDevice, VirtualReply};

struct V2Firmware {
    config: Vec<u8>,
}

impl V2Firmware {
    fn new() -> Self {
        let mut config = vec![0u8; 63];
        (config[1], config[2]) = (0x20, 0x20);
        for (ix, dpi) in [400u16, 800, 1600, 3200, 6400, 12_800].iter().enumerate() {
            config[4 + ix * 2..6 + ix * 2].copy_from_slice(&dpi.to_le_bytes());
        }
        (config[16], config[18], config[19]) = (3, 4, 5);
        // Type 0 is the factory function of each button.
        for slot in 0..6u8 {
            config[20 + usize::from(slot) * 4] = slot << 4;
        }
        Self { config }
    }

    fn set_flag(&mut self, mask: u8, code: u8) {
        match code {
            1 => self.config[17] |= mask,
            2 => self.config[17] &= !mask,
            _ => assert_eq!(code, 0),
        }
    }
}

impl VirtualFirmware for V2Firmware {
    fn handle(&mut self, kind: ReportKind, report: &[u8]) -> Vec<VirtualReply> {
        assert_eq!(kind, ReportKind::Feature);
        let tokens: Vec<u8> = report[1..].iter().map(|byte| byte ^ 0xFF).collect();
        let payload = match tokens[0] {
            0x04 => b"\x085.46.2.4".to_vec(),
            0x67 => self.config.clone(),
            0x0A => {
                assert_eq!(tokens[1], u8::from(tokens[2] > 0));
                self.config[19] = tokens[2];
                Vec::new()
            }
            0x42 => {
                self.config[17] = (self.config[17] & !3) | tokens[1];
                self.set_flag(0x04, tokens[2]);
                self.set_flag(0x08, tokens[3]);
                self.set_flag(0x10, tokens[4]);
                if tokens[8] == 1 {
                    self.config[49] = tokens[9];
                }
                Vec::new()
            }
            0x52 => {
                assert_eq!((report[0], tokens[2]), (0x12, 0));
                let at = 20 + usize::from(tokens[1]) * 4;
                self.config[at] = (tokens[1] << 4) | tokens[3];
                self.config[at + 1..at + 4].copy_from_slice(&tokens[4..7]);
                Vec::new()
            }
            0x57 => {
                self.config.copy_from_slice(&tokens[1..64]);
                Vec::new()
            }
            other => panic!("the driver sent command 0x{other:02X}"),
        };
        if payload.is_empty() {
            return Vec::new();
        }
        let mut body = [0u8; 63];
        body[..payload.len()].copy_from_slice(&payload);
        let mut reply = vec![report[0], tokens[0] ^ 0xFF];
        reply.extend(body.iter().map(|byte| byte ^ 0xFF));
        vec![VirtualReply::Feature(reply)]
    }
}

struct V3Firmware {
    settings: Vec<u8>,
    dpi: Vec<u8>,
    buttons: Vec<u8>,
    lift_off: u8,
}

impl V3Firmware {
    fn new() -> Self {
        let mut dpi = vec![0, 0, 3, 0, 0];
        for value in [400u16, 800, 1600, 3200, 6400, 12_800] {
            dpi.extend_from_slice(&value.to_le_bytes());
        }
        Self {
            settings: vec![0, 0, 0, 5, 0, 0, 0, 4, 4, 0xAA],
            dpi,
            // Left, Right, Middle, Forward, Back, and a DPI button that was never assigned.
            buttons: vec![0, 1, 0, 0, 2, 0, 0, 4, 0, 0, 16, 0, 0, 8, 0, 0xFF, 0, 0],
            lift_off: 0,
        }
    }
}

impl VirtualFirmware for V3Firmware {
    fn handle(&mut self, kind: ReportKind, report: &[u8]) -> Vec<VirtualReply> {
        assert_eq!(kind, ReportKind::Output);
        let command = u16::from_le_bytes([report[4], report[5]]);
        let data = &report[8..8 + usize::from(report[3])];
        let reply = match command {
            0x0001 => {
                assert_eq!(data, [0, 0, 6]);
                self.buttons.clone()
            }
            0x0002 => self.settings.clone(),
            0x0003 => self.dpi.clone(),
            0x0009 => vec![self.lift_off],
            0x0900 => {
                let mut info = vec![0x37, 0x38, 0x34, 0x40, 3, 0, 0, 0, 0, 0];
                info.extend_from_slice(&[1, 0, 80, 0]);
                info
            }
            0x0101 => {
                assert_eq!(data[..3], [0, 0, 6]);
                self.buttons = data[3..].to_vec();
                return Vec::new();
            }
            0x0102 => {
                assert_eq!(data[9], 0xAA, "unknown bytes must be echoed");
                self.settings = data.to_vec();
                return Vec::new();
            }
            0x0103 => {
                // Reads and writes order the header differently.
                self.dpi = vec![data[0], data[1], data[3], data[4], data[2]];
                self.dpi.extend_from_slice(&data[5..]);
                return Vec::new();
            }
            0x0109 => {
                self.lift_off = data[1];
                return Vec::new();
            }
            other => panic!("the driver sent command 0x{other:04X}"),
        };
        let frame = v3::encode_frame(command, &reply).unwrap();
        vec![VirtualReply::Input(frame.to_vec())]
    }
}

fn descriptor(pid: u16) -> HidDeviceDescriptor {
    let path = format!("virtual://{pid:04X}");
    HidDeviceDescriptor::new(v2::MCHOSE_VID, pid, 0xFF01, 1, 1, path)
}

const V2_WIRED_ULTRA_PLUS: u16 = 0x4021;
const V3_WIRED_FIVE_STEP: u16 = 0x4034;

#[test]
fn a_v2_mouse_keeps_what_the_driver_writes() {
    let mouse = VirtualHidDevice::new(descriptor(V2_WIRED_ULTRA_PLUS), V2Firmware::new());
    let mut device = MchoseDevice::open(mouse, false, None).unwrap();
    check_pointer_round_trip(&mut device);
    check_button_round_trip(&mut device);
}

#[test]
fn a_v3_mouse_keeps_what_the_driver_writes() {
    let mouse = VirtualHidDevice::new(descriptor(V3_WIRED_FIVE_STEP), V3Firmware::new());
    let mut device = MchoseDevice::open(mouse, false, None).unwrap();
    check_pointer_round_trip(&mut device);
    check_button_round_trip(&mut device);
}

#[test]
fn a_v3_button_write_echoes_records_it_does_not_understand() {
    let mut firmware = V3Firmware::new();
    // Back holds a seven-byte macro record.
    firmware.buttons = vec![
        0, 1, 0, 0, 2, 0, 0, 4, 0, 0, 16, 0, 0x23, 1, 2, 3, 4, 5, 6, 7,
    ];
    firmware.buttons.extend_from_slice(&[1, 0, 0, 0]);
    let mouse = VirtualHidDevice::new(descriptor(V3_WIRED_FIVE_STEP), firmware);
    let mut device = MchoseDevice::open(mouse, false, None).unwrap();
    let buttons = device.read_buttons().unwrap();
    assert_eq!(buttons.action(ButtonId::Back), Some(ButtonAction::Other));
    let copy = ButtonAction::Key {
        modifiers: 1,
        usage: 6,
    };
    device.set_button(ButtonId::Forward, copy).unwrap();
    let mut expected = vec![
        0, 1, 0, 0, 2, 0, 0, 4, 0, 0x13, 1, 6, 0x23, 1, 2, 3, 4, 5, 6, 7,
    ];
    expected.extend_from_slice(&[1, 0, 0, 0]);
    assert_eq!(device.transport().inner().firmware().buttons, expected);
}

#[test]
fn a_cut_v3_button_table_is_an_error() {
    let mut firmware = V3Firmware::new();
    firmware.buttons.truncate(10);
    let mouse = VirtualHidDevice::new(descriptor(V3_WIRED_FIVE_STEP), firmware);
    let mut device = MchoseDevice::open(mouse, false, None).unwrap();
    assert!(device.read_buttons().is_err());
}

#[test]
fn dry_run_logs_writes_without_sending_them() {
    let mouse = VirtualHidDevice::new(descriptor(V2_WIRED_ULTRA_PLUS), V2Firmware::new());
    let mut device = MchoseDevice::open(mouse, true, None).unwrap();
    let state = device.read_pointer_state().unwrap();
    call_every_setter(&mut device, &state).unwrap();
    for sent in device.transport().inner().sent_reports() {
        assert!(matches!(sent.bytes[1] ^ 0xFF, 0x04 | 0x67));
    }

    let mouse = VirtualHidDevice::new(descriptor(V3_WIRED_FIVE_STEP), V3Firmware::new());
    let mut device = MchoseDevice::open(mouse, true, None).unwrap();
    let state = device.read_pointer_state().unwrap();
    call_every_setter(&mut device, &state).unwrap();
    for sent in device.transport().inner().sent_reports() {
        assert_ne!(sent.bytes[5], 0x01, "a write reached the mouse");
    }
}
