use std::collections::BTreeMap;

use super::*;
use agnoperiph_transport::conformance::{
    call_every_setter, check_button_round_trip, check_pointer_round_trip,
};
use agnoperiph_transport::{
    HidDeviceDescriptor, PacketValidator, ReportKind, VirtualFirmware, VirtualHidDevice,
    VirtualReply,
};

use crate::protocol::{PACKET_LEN, status};

/// XVI firmware: one value per `(page, command)` or short command, with the stage table apart.
struct XviFirmware {
    dialect: Dialect,
    target: u8,
    paged: BTreeMap<(u8, u8), Vec<u8>>,
    short: BTreeMap<u8, Vec<u8>>,
    /// `[function, length, data…]` of each button id.
    buttons: BTreeMap<u8, Vec<u8>>,
    is_asleep: bool,
    /// Status bytes sent before each real answer.
    preamble: Vec<u8>,
}

impl XviFirmware {
    fn new(product: &XviProduct) -> Self {
        let stages = [0x01, 0x90, 0x01, 0x90, 0x03, 0x20, 0x03, 0x20];
        let mut table = vec![1, 2];
        table.extend_from_slice(&stages);
        let mut paged = BTreeMap::from([
            ((0, 0x01), vec![1, 0, 0, 0x18]),
            ((0, 0x03), vec![1, 64]),
            ((0, 0x05), vec![1]),
            ((1, 0x01), table),
            ((1, 0x02), vec![1, 2]),
        ]);
        let mut short = BTreeMap::new();
        let lod = product.lods[0].1;
        if product.dialect == Dialect::GWolves {
            short.insert(0x0F, vec![1, 64]);
            short.insert(0x02, vec![1]);
            short.insert(0x05, vec![4, 7, 8, 9]);
            short.insert(0x06, vec![lod]);
            short.insert(0x07, vec![0]);
            short.insert(0x11, vec![0]);
        } else {
            paged.insert((0, 0x08), vec![1, 4]);
            paged.insert((1, 0x00), vec![1, 1]);
            paged.insert((1, 0x04), vec![1, 0]);
            paged.insert((1, 0x08), vec![1, lod]);
            paged.insert((1, 0x09), vec![1, 0]);
            paged.insert((1, 0x0A), vec![1, 0]);
            paged.insert((0, 0x07), vec![1, 0x01, 0x2C]);
            paged.insert((1, 0x14), vec![1, 0]);
        }
        let buttons = BTreeMap::from([
            (1, vec![1, 1, 1]),
            (2, vec![1, 1, 2]),
            (3, vec![1, 1, 3]),
            (4, vec![1, 1, 4]),
            (5, vec![1, 1, 5]),
            (0x14, vec![7, 1, 6]),
        ]);
        Self {
            dialect: product.dialect,
            target: product.target,
            paged,
            short,
            buttons,
            is_asleep: false,
            preamble: Vec::new(),
        }
    }

    fn answer_button(&mut self, command: u8, args: &[u8], len: usize) -> (u8, usize, Vec<u8>) {
        let [profile, id, 0] = args[..3] else {
            panic!("the third button argument must be zero");
        };
        match command {
            0x80 => assert_eq!((args[3], args[4], len), (0xFF, 10, 15)),
            0x00 => {
                let end = 5 + usize::from(args[4]);
                assert_eq!(len, end, "the length byte must cover the record");
                assert_ne!(id, 1, "these mice protect the left button");
                self.buttons.insert(id, args[3..end].to_vec());
            }
            other => panic!("the driver sent button command 0x{other:02X}"),
        }
        let mut reply = vec![profile, id, 0];
        reply.extend_from_slice(&self.buttons[&id]);
        (status::OK, 6, reply)
    }

    fn answer(&mut self, request: &[u8]) -> (u8, usize, Vec<u8>) {
        if request[1] != 0 {
            assert_eq!(self.dialect, Dialect::GWolves);
            let (length, command) = (usize::from(request[1]), request[2]);
            let key = command & 0x7F;
            let Some(stored) = self.short.get_mut(&key) else {
                return (status::UNSUPPORTED, 4, Vec::new());
            };
            if command & 0x80 == 0 {
                assert!(length >= stored.len());
                let len = stored.len();
                stored.copy_from_slice(&request[4..4 + len]);
            }
            return (status::OK, 4, stored.clone());
        }
        assert_eq!(request[2], self.target, "wrong target byte");
        let (page, command) = (request[4], request[5]);
        if page == 3 {
            return self.answer_button(command, &request[6..], usize::from(request[3]));
        }
        let key = (page, command & 0x7F);
        let Some(stored) = self.paged.get_mut(&key) else {
            return (status::UNSUPPORTED, 6, Vec::new());
        };
        if command & 0x80 == 0 {
            let len = if key == (1, 0x01) {
                2 + usize::from(request[7]) * 4
            } else {
                stored.len()
            };
            assert!(
                usize::from(request[3]) >= len,
                "the length byte cuts the data"
            );
            *stored = request[6..6 + len].to_vec();
        }
        (status::OK, 6, stored.clone())
    }
}

impl VirtualFirmware for XviFirmware {
    fn handle(&mut self, kind: ReportKind, report: &[u8]) -> Vec<VirtualReply> {
        assert_eq!(kind, ReportKind::Feature);
        assert_eq!(report.len(), PACKET_LEN + 1);
        let request = &report[1..];
        let (code, offset, data) = if self.is_asleep {
            (status::ASLEEP, 6, Vec::new())
        } else {
            self.answer(request)
        };
        let packet = |code: u8| {
            let mut packet = report.to_vec();
            packet[1] = code;
            packet
        };
        let mut replies: Vec<_> = self.preamble.iter().map(|&c| packet(c)).collect();
        let mut last = packet(code);
        last[1 + offset..][..data.len()].copy_from_slice(&data);
        replies.push(last);
        replies.into_iter().map(VirtualReply::Feature).collect()
    }
}

fn virtual_mouse(product: &XviProduct) -> VirtualHidDevice<XviFirmware> {
    let path = format!("virtual://{:04X}", product.pid);
    VirtualHidDevice::new(
        HidDeviceDescriptor::new(product.vid, product.pid, 0xFF00, 1, 2, path),
        XviFirmware::new(product),
    )
}

fn product_with(dialect: Dialect) -> XviProduct {
    *PRODUCTS.iter().find(|p| p.dialect == dialect).unwrap()
}

#[test]
fn every_catalogued_mouse_keeps_what_the_driver_writes() {
    for product in PRODUCTS {
        let mut device = XviDevice::open(virtual_mouse(product), false, None).unwrap();
        assert_eq!(device.info().firmware_version.as_deref(), Some("1.0.0.24"));
        assert_eq!(device.read_battery().unwrap().percentage, Some(64));
        if product.dialect == Dialect::BatteryOnly {
            assert!(device.as_pointer_mut().is_none());
        } else {
            check_pointer_round_trip(&mut device);
        }
        if product.buttons().is_empty() {
            assert!(device.as_buttons_mut().is_none());
        } else {
            check_button_round_trip(&mut device);
        }
    }
}

fn lunafury() -> XviProduct {
    lookup_product(0x373E, 0x0054).unwrap()
}

#[test]
fn a_macro_button_is_shown_but_never_overwritten() {
    let mut mouse = virtual_mouse(&lunafury());
    let binding = vec![0x10, 4, 0, 1, 0, 3];
    mouse.firmware_mut().buttons.insert(4, binding.clone());
    let mut device = XviDevice::open(mouse, false, None).unwrap();
    let buttons = device.read_buttons().unwrap();
    assert_eq!(buttons.action(ButtonId::Back), Some(ButtonAction::Other));
    assert!(
        device
            .set_button(ButtonId::Back, ButtonAction::DpiUp)
            .is_err()
    );
    assert_eq!(device.transport().inner().firmware().buttons[&4], binding);
}

#[test]
fn never_sleeping_is_shown_as_zero_seconds() {
    for stored in [[0xFF, 0xFF], [0xFF, 0x00], [0x00, 0x00]] {
        let mut mouse = virtual_mouse(&lunafury());
        let value = vec![1, stored[0], stored[1]];
        mouse.firmware_mut().paged.insert((0, 0x07), value);
        let mut device = XviDevice::open(mouse, false, None).unwrap();
        let state = device.read_pointer_state().unwrap();
        assert_eq!(state.sleep_timeout_s, Some(0));
    }
}

#[test]
fn a_debounce_write_keeps_the_other_gwolves_timings() {
    let product = product_with(Dialect::GWolves);
    let mut device = XviDevice::open(virtual_mouse(&product), false, None).unwrap();
    device.set_debounce_ms(DebounceMs::new(2)).unwrap();
    let firmware = device.transport().inner().firmware();
    assert_eq!(firmware.short[&0x05], [2, 7, 8, 9]);
}

#[test]
fn pending_busy_and_foreign_replies_are_polled_past() {
    for dialect in [Dialect::Paged, Dialect::GWolves] {
        let mut mouse = virtual_mouse(&product_with(dialect));
        mouse.firmware_mut().preamble = vec![0x00, status::PENDING, status::BUSY];
        let mut device = XviDevice::open(mouse, false, None).unwrap();
        check_pointer_round_trip(&mut device);
    }
}

#[test]
fn a_sleeping_mouse_is_reported_as_not_connected() {
    let mut mouse = virtual_mouse(&product_with(Dialect::Paged));
    mouse.firmware_mut().is_asleep = true;
    let err = XviDevice::open(mouse, false, None).unwrap_err();
    assert!(matches!(err, CoreError::NotConnected(_)), "{err}");
}

#[test]
fn an_empty_stage_table_is_an_error() {
    let mut mouse = virtual_mouse(&product_with(Dialect::Paged));
    mouse.firmware_mut().paged.insert((1, 0x01), vec![1, 0]);
    let mut device = XviDevice::open(mouse, false, None).unwrap();
    assert!(device.read_pointer_state().is_err());
}

#[test]
fn dry_run_logs_writes_without_sending_them() {
    for dialect in [Dialect::Paged, Dialect::GWolves] {
        let mouse = virtual_mouse(&product_with(dialect));
        let mut device = XviDevice::open(mouse, true, None).unwrap();
        let state = device.read_pointer_state().unwrap();
        let result = call_every_setter(&mut device, &state);
        assert_eq!(result.is_ok(), dialect == Dialect::Paged);
        for sent in device.transport().inner().sent_reports() {
            let command = if sent.bytes[2] == 0 { 6 } else { 3 };
            assert_ne!(sent.bytes[command] & 0x80, 0, "a write reached the mouse");
        }
    }
}

#[test]
fn unknown_writes_are_blocked_before_the_wire() {
    // Profile reset, pairing and power commands exist on real mice but are not in the allow-list.
    for (page, command) in [(0, 0x06), (0, 0x0B), (0, 0x12), (2, 0x04), (3, 0x01)] {
        let frame = encode_frame(2, 2, page, command, &[1]).unwrap();
        assert!(
            validator()
                .validate_outgoing(ReportKind::Feature, &frame)
                .is_err()
        );
    }
    let frame = encode_short_frame(2, 0x0A, true, &[1]).unwrap();
    assert!(
        validator()
            .validate_outgoing(ReportKind::Feature, &frame)
            .is_err()
    );
}

#[test]
fn frames_match_the_reference_bytes() {
    // `pwnageSetDpiStagesRequest([[800, 800], [1600, 1600]])`.
    let stages =
        [800, 1600].map(|dpi| DpiStage::new(0, agnoperiph_core::DpiValue::new(dpi).unwrap()));
    let args = encode_dpi_stages(1, &stages).unwrap();
    let frame = encode_frame(2, 10, 1, 0x01, &args).unwrap();
    assert_eq!(
        frame[..17],
        [
            0, 0, 0, 2, 10, 1, 1, 1, 2, 0x03, 0x20, 0x03, 0x20, 0x06, 0x40, 0x06, 0x40
        ]
    );
    // `gwolvesXviLegacy(2, 0x02, true, [0x80])`: 8000 Hz.
    let frame = encode_short_frame(2, 0x02, true, &[0x80]).unwrap();
    assert_eq!(frame[..6], [0, 0, 2, 2, 1, 0x80]);
}
