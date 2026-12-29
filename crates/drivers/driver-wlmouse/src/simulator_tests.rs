//! Driver checks against a firmware simulator written from `docs/protocols/wlmouse-hid.md`.

use std::collections::BTreeMap;

use super::*;
use crate::protocol::status;
use agnoperiph_transport::conformance::{
    call_every_setter, check_button_round_trip, check_pointer_round_trip,
};
use agnoperiph_transport::{
    HidDeviceDescriptor, ReportKind, VirtualFirmware, VirtualHidDevice, VirtualReply,
};

struct WLmouseFirmware {
    /// Setting value per `(page, command)`, without the leading profile byte.
    fields: BTreeMap<(u8, u8), Vec<u8>>,
    /// `[function, length, data…]` of each button id.
    buttons: BTreeMap<u8, Vec<u8>>,
    /// Length of a lift-off write: the Beast X V2 adds a mode byte.
    lod_len: usize,
}

impl WLmouseFirmware {
    fn new(profile: WLmouseProductProfile) -> Self {
        let mut stages = vec![2];
        stages.extend_from_slice(&[0x03, 0x20, 0x03, 0x20, 0x06, 0x40, 0x06, 0x40]);
        let lod_len = if profile.is_beast_x_v2() { 2 } else { 1 };
        Self {
            fields: BTreeMap::from([
                ((0, 0x07), vec![0x00, 0x3C]),
                ((0, 0x08), vec![4]),
                ((1, 0x00), vec![1]),
                ((1, 0x01), stages),
                ((1, 0x02), vec![1]),
                ((1, 0x04), vec![0]),
                ((1, 0x08), vec![1, 3][..lod_len].to_vec()),
                ((1, 0x09), vec![0]),
                ((1, 0x0A), vec![0]),
                ((1, 0x14), vec![0]),
            ]),
            buttons: (1..=5).map(|id| (id, vec![1, 1, id])).collect(),
            lod_len,
        }
    }

    fn answer(&mut self, page: u8, command: u8, args: &[u8]) -> Vec<u8> {
        match (page, command) {
            (0, 0x81) => return vec![0, 0, 2, 14],
            (0, 0x83) => return vec![0, 91],
            (0, 0x85) => return vec![2],
            (3, 0x80) => {
                assert_eq!(args[2..], [0, 0xFF, 10]);
                let mut reply = args[..3].to_vec();
                reply.extend_from_slice(&self.buttons[&args[1]]);
                return reply;
            }
            (3, 0x00) => {
                assert_eq!(args.len(), 5 + usize::from(args[4]));
                self.buttons.insert(args[1], args[3..].to_vec());
                return args.to_vec();
            }
            _ => {}
        }
        assert_eq!(args[0], 2, "the active profile must be addressed");
        let key = (page, command & 0x7F);
        let stored = self
            .fields
            .get_mut(&key)
            .unwrap_or_else(|| panic!("the driver sent page {page} command 0x{command:02X}"));
        if command & 0x80 == 0 {
            if key == (1, 0x08) {
                assert_eq!(args.len(), 1 + self.lod_len);
            }
            *stored = args[1..].to_vec();
        }
        let mut reply = vec![2];
        reply.extend_from_slice(stored);
        reply
    }
}

impl VirtualFirmware for WLmouseFirmware {
    fn handle(&mut self, kind: ReportKind, report: &[u8]) -> Vec<VirtualReply> {
        assert_eq!(kind, ReportKind::Feature);
        assert_eq!(report[3], target::MOUSE);
        let (page, command) = (report[5], report[6]);
        // A read names how many bytes it wants; only a write counts its arguments.
        let len = match (page, command) {
            (3, 0x80) => 5,
            _ if command & 0x80 != 0 => 2,
            _ => usize::from(report[4]),
        };
        let data = self.answer(page, command, &report[7..7 + len]);
        let mut reply = vec![0u8; WLMOUSE_HID_BUFFER_LEN];
        reply[1] = status::OK;
        reply[3] = target::MOUSE;
        reply[4] = u8::try_from(data.len()).unwrap();
        reply[5] = page;
        reply[6] = command;
        reply[7..7 + data.len()].copy_from_slice(&data);
        vec![VirtualReply::Feature(reply)]
    }
}

fn virtual_mouse(profile: WLmouseProductProfile) -> VirtualHidDevice<WLmouseFirmware> {
    let path = format!("virtual://{:04X}", profile.pid);
    VirtualHidDevice::new(
        HidDeviceDescriptor::new(WLMOUSE_VID, profile.pid, 0xFF00, 1, 1, path),
        WLmouseFirmware::new(profile),
    )
}

#[test]
fn every_catalogued_mouse_keeps_what_the_driver_writes() {
    for &profile in WLMOUSE_PRODUCTS {
        let mut device = WLmouseDevice::open(virtual_mouse(profile), false, None).unwrap();
        check_pointer_round_trip(&mut device);
        if profile.is_beast_x_v2() {
            check_button_round_trip(&mut device);
        } else {
            assert!(device.as_buttons_mut().is_none());
        }
    }
}

#[test]
fn dry_run_logs_writes_without_sending_them() {
    let profile = lookup_product(0xA856).unwrap();
    let mut device = WLmouseDevice::open(virtual_mouse(profile), true, None).unwrap();
    let state = device.read_pointer_state().unwrap();
    call_every_setter(&mut device, &state).unwrap();
    for sent in device.transport().inner().sent_reports() {
        assert_ne!(sent.bytes[6] & 0x80, 0, "a write reached the mouse");
    }
}
