use std::collections::BTreeMap;

use super::*;
use agnoperiph_transport::conformance::{
    call_every_setter, check_button_round_trip, check_pointer_round_trip,
};
use agnoperiph_transport::{
    HidDeviceDescriptor, MemoryPacketSink, ReportKind, VirtualFirmware, VirtualHidDevice,
    VirtualReply,
};

use crate::protocol::{ARESON_REPLY_REPORT_ID, DpiEncoding, REPORT_ID, compute_checksum};

/// Report-8 firmware with byte-addressed flash.
struct CompxFirmware {
    flash: BTreeMap<u16, u8>,
    identity: [u8; 3],
    reply_report: u8,
    needs_host_control: bool,
    is_under_host_control: bool,
    is_asleep: bool,
    busy_replies: u8,
}

impl CompxFirmware {
    fn new(entry: CompxInterface, model: &CompxModel, identity: [u8; 3]) -> Self {
        let mut firmware = Self {
            flash: BTreeMap::new(),
            identity,
            reply_report: if entry.vid == ARESON_VID {
                ARESON_REPLY_REPORT_ID
            } else {
                REPORT_ID
            },
            needs_host_control: entry.needs_host_control,
            is_under_host_control: false,
            is_asleep: false,
            busy_replies: 0,
        };
        firmware.seed(flash::POLL_RATE, &seal_field(&[1]));
        firmware.seed(flash::DPI_STAGE_COUNT, &seal_field(&[3]));
        firmware.seed(flash::ACTIVE_DPI_STAGE, &seal_field(&[1]));
        firmware.seed(flash::LIFT_OFF_DISTANCE, &seal_field(&[1]));
        firmware.seed(flash::DEBOUNCE_MS, &seal_field(&[4]));
        firmware.seed(flash::MOTION_SYNC, &seal_field(&[0]));
        firmware.seed(flash::ANGLE_SNAPPING, &seal_field(&[0]));
        firmware.seed(flash::RIPPLE_CONTROL, &seal_field(&[0]));
        firmware.seed(flash::SLEEP, &seal_field(&[6]));
        firmware.seed(flash::PERFORMANCE_TIME, &seal_field(&[6]));
        firmware.seed(flash::ANGLE_TUNING, &seal_field(&[0]));
        firmware.seed(flash::ANGLE_TUNING_ENABLED, &seal_field(&[0]));
        firmware.seed(0x60, &FACTORY_BUTTONS);
        for (ix, dpi) in (0u8..).zip([400, 800, 1600]) {
            let stage = DpiStage::new(ix, agnoperiph_core::DpiValue::new(dpi).unwrap());
            let record = encode_dpi_stage(model.encoding, &stage).unwrap();
            let address = model.encoding.stages_address() + u16::from(ix) * model.encoding.stride();
            firmware.seed(address, &record);
        }
        firmware
    }

    fn seed(&mut self, address: u16, bytes: &[u8]) {
        for (offset, byte) in (0u16..).zip(bytes) {
            self.flash.insert(address + offset, *byte);
        }
    }

    fn reply(&self, request: &[u8], status: u8, payload: &[u8]) -> Vec<VirtualReply> {
        let mut frame = [0u8; PACKET_LEN];
        frame[..6].copy_from_slice(&request[..6]);
        frame[2] = status;
        frame[6..6 + payload.len()].copy_from_slice(payload);
        frame[16] = compute_checksum(&frame[..16]);
        frame[0] = self.reply_report;
        vec![VirtualReply::Input(frame.to_vec())]
    }
}

impl VirtualFirmware for CompxFirmware {
    fn handle(&mut self, kind: ReportKind, report: &[u8]) -> Vec<VirtualReply> {
        let expects_feature = self.reply_report == ARESON_REPLY_REPORT_ID;
        assert_eq!(kind == ReportKind::Feature, expects_feature);
        assert_eq!(report.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0x55);
        let address = u16::from_be_bytes([report[3], report[4]]);
        let len = usize::from(report[5]);
        match report[1] {
            command::HANDSHAKE => {
                let [cid, mid, kind] = if self.is_asleep {
                    [0; 3]
                } else {
                    self.identity
                };
                self.reply(report, 0, &[9, 9, 9, 9, cid, mid, kind, 0])
            }
            command::DEVICE_ONLINE => {
                if self.busy_replies > 0 {
                    self.busy_replies -= 1;
                    return self.reply(report, 0, &[0, 0, 0, 0, 1]);
                }
                self.is_under_host_control = report[6] == 1 && !self.is_asleep;
                self.reply(report, 0, &[u8::from(!self.is_asleep)])
            }
            command::BATTERY => self.reply(report, 0, &[76, 1, 0x0F, 0xA0]),
            command::FIRMWARE => self.reply(report, 0, &[1, 0x18]),
            _ if self.is_asleep => Vec::new(),
            command::READ_FLASH | command::WRITE_FLASH
                if self.needs_host_control && !self.is_under_host_control =>
            {
                self.reply(report, 1, &[])
            }
            command::READ_FLASH => {
                let bytes: Vec<u8> = (address..)
                    .take(len)
                    .map(|at| self.flash.get(&at).copied().unwrap_or(0xFF))
                    .collect();
                self.reply(report, 0, &bytes)
            }
            command::WRITE_FLASH => {
                let bytes = report[6..6 + len].to_vec();
                self.seed(address, &bytes);
                self.reply(report, 0, &bytes)
            }
            other => panic!("the driver sent command 0x{other:02X}"),
        }
    }
}

/// Slots 0 to 7 of a new mouse, written out by hand from the protocol document.
#[rustfmt::skip]
const FACTORY_BUTTONS: [u8; 32] = [
    0x01, 0x01, 0x00, 0x53, 0x01, 0x02, 0x00, 0x52, 0x01, 0x04, 0x00, 0x50, 0x01, 0x08, 0x00, 0x4C,
    0x01, 0x10, 0x00, 0x44, 0x02, 0x01, 0x00, 0x52, 0x01, 0x08, 0x00, 0x4C, 0x01, 0x10, 0x00, 0x44,
];

type Virtual = VirtualHidDevice<CompxFirmware>;

/// Every catalogue entry with each identity it can meet.
fn every_mouse() -> Vec<(CompxInterface, CompxModel, [u8; 3])> {
    let mut mice = Vec::new();
    for entry in INTERFACES.iter().copied() {
        if let Identity::Fixed(model) = entry.identity {
            mice.push((entry, model, [0, 0, 0]));
            continue;
        }
        let brand_cids: &[u8] = match entry.pid {
            0xF515 | 0xF517 => &[0x3E, 0x7C],
            0xF5F6 | 0xF5F7 => &[0x3E],
            0xF524 | 0xF526 | 0xF527 => &[0x07],
            0xFB35 => &[0x17],
            0xF54B | 0xF575 | 0xF548 | 0xF577 | 0xF576 | 0xF549 => &[0x12],
            0xF520 | 0xF522 | 0xF523 | 0xF5BB => &[0x0E],
            0x3854 => &[0x01],
            _ => &[0x06],
        };
        for &cid in brand_cids {
            let known: Vec<_> = (1..=0x2F)
                .filter_map(|mid| Some((mid, model_for_identity(entry.vid, cid, mid)?)))
                .collect();
            assert!(!known.is_empty(), "{:04X} has no model", entry.pid);
            let mut names = Vec::new();
            for (mid, model) in known {
                if !names.contains(&model.name) {
                    names.push(model.name);
                    mice.push((entry, model, [cid, mid, 5]));
                }
            }
        }
    }
    mice
}

fn virtual_mouse(entry: CompxInterface, model: &CompxModel, identity: [u8; 3]) -> Virtual {
    let path = format!("virtual://{:04X}", entry.pid);
    VirtualHidDevice::new(
        HidDeviceDescriptor::new(entry.vid, entry.pid, USAGE_PAGE, 2, 1, path),
        CompxFirmware::new(entry, model, identity),
    )
}

fn scyrox_v8s() -> (CompxInterface, CompxModel, [u8; 3]) {
    let entry = lookup_interface(0x3554, 0xF517).unwrap();
    let model = model_for_identity(0x3554, 0x3E, 5).unwrap();
    (entry, model, [0x3E, 5, 5])
}

fn pulsar_nordic() -> (CompxInterface, CompxModel, [u8; 3]) {
    let entry = lookup_interface(0x3554, 0xF508).unwrap();
    let model = model_for_identity(0x3554, 6, 1).unwrap();
    (entry, model, [6, 1, 1])
}

#[test]
fn every_catalogued_mouse_keeps_what_the_driver_writes() {
    for (entry, model, identity) in every_mouse() {
        let mut device = CompxDevice::open(virtual_mouse(entry, &model, identity), false, None)
            .unwrap_or_else(|err| panic!("{} ({:04X}): {err}", model.name, entry.pid));
        assert_eq!(device.info().model_name, model.name);
        assert_eq!(device.info().vendor, model.vendor);
        assert_eq!(device.read_battery().unwrap().percentage, Some(76));
        check_pointer_round_trip(&mut device);
        if model.buttons.is_empty() {
            assert!(device.as_buttons_mut().is_none());
        } else {
            check_button_round_trip(&mut device);
        }
    }
}

#[test]
fn a_macro_button_is_shown_but_never_overwritten() {
    let (entry, model, identity) = scyrox_v8s();
    let mut mouse = virtual_mouse(entry, &model, identity);
    let shortcut = [0x05, 0x00, 0x00, 0x50];
    mouse.firmware_mut().seed(0x74, &shortcut);
    let mut device = CompxDevice::open(mouse, false, None).unwrap();
    let buttons = device.read_buttons().unwrap();
    assert_eq!(buttons.action(ButtonId::Dpi), Some(ButtonAction::Other));
    assert!(
        device
            .set_button(ButtonId::Dpi, ButtonAction::DpiUp)
            .is_err()
    );
    device
        .set_button(ButtonId::Back, ButtonAction::DpiUp)
        .unwrap();
    let flash = &device.transport().inner().firmware().flash;
    let record: Vec<u8> = (0x74..0x78).map(|at| flash[&at]).collect();
    assert_eq!(record, shortcut);
}

#[test]
fn a_button_write_changes_four_bytes_only() {
    let (entry, model, identity) = pulsar_nordic();
    let mut device =
        CompxDevice::open(virtual_mouse(entry, &model, identity), false, None).unwrap();
    let before = device.transport().inner().firmware().flash.clone();
    device
        .set_button(ButtonId::Forward, ButtonAction::DpiDown)
        .unwrap();
    let after = &device.transport().inner().firmware().flash;
    let changed: Vec<_> = after
        .iter()
        .filter(|(at, byte)| before.get(at) != Some(byte))
        .map(|(at, byte)| (*at, *byte))
        .collect();
    assert_eq!(changed, [(0x70, 0x02), (0x71, 0x03), (0x73, 0x50)]);
}

#[test]
fn sleep_and_angle_reach_every_documented_byte() {
    let (entry, model, identity) = scyrox_v8s();
    let mut device =
        CompxDevice::open(virtual_mouse(entry, &model, identity), false, None).unwrap();
    device.set_sleep_timeout(300).unwrap();
    device.set_angle_tuning(-5).unwrap();
    let flash = &device.transport().inner().firmware().flash;
    let field = |at: u16| [flash[&at], flash[&(at + 1)]];
    assert_eq!(field(173), [30, 0x37]);
    assert_eq!(field(183), [30, 0x37]);
    assert_eq!(field(189), [0xFB, 0x5A]);
    assert_eq!(field(191), [1, 0x54]);
}

#[test]
fn stale_frames_and_notifications_do_not_reach_the_state() {
    let (entry, model, identity) = pulsar_nordic();
    let notification = encode_frame(0x0A, 0, 4, &[1, 2, 3, 4]).unwrap().to_vec();
    let mouse = virtual_mouse(entry, &model, identity).with_notification_noise(notification);
    let mut device = CompxDevice::open(mouse, false, None).unwrap();
    check_pointer_round_trip(&mut device);
}

#[test]
fn a_late_reply_for_another_flash_field_is_skipped() {
    let (entry, model, identity) = scyrox_v8s();
    // Same command and length as a scalar read, but the address of the debounce field.
    let late = encode_frame(
        command::READ_FLASH,
        flash::DEBOUNCE_MS,
        2,
        &seal_field(&[9]),
    )
    .unwrap();
    let mouse = virtual_mouse(entry, &model, identity).with_notification_noise(late.to_vec());
    let mut device = CompxDevice::open(mouse, false, None).unwrap();
    let state = device.read_pointer_state().unwrap();
    assert_eq!(state.dpi_stages.len(), 3);
    assert_eq!(state.polling_rate, PollingRateHz::Hz1000);
}

#[test]
fn a_sleeping_mouse_is_reported_as_not_connected() {
    let (entry, model, identity) = scyrox_v8s();
    let mut mouse = virtual_mouse(entry, &model, identity);
    mouse.firmware_mut().is_asleep = true;
    let err = CompxDevice::open(mouse, false, None).unwrap_err();
    assert!(matches!(err, CoreError::NotConnected(_)), "{err}");
}

#[test]
fn a_busy_receiver_is_polled_until_it_is_free() {
    let (entry, model, identity) = pulsar_nordic();
    let mut mouse = virtual_mouse(entry, &model, identity);
    mouse.firmware_mut().busy_replies = 3;
    let mut device = CompxDevice::open(mouse, false, None).unwrap();
    assert_eq!(device.read_pointer_state().unwrap().dpi_stages.len(), 3);

    let mut mouse = virtual_mouse(entry, &model, identity);
    mouse.firmware_mut().busy_replies = u8::MAX;
    let mut device = CompxDevice::open(mouse, false, None).unwrap();
    assert!(device.read_pointer_state().is_err());
}

#[test]
fn an_unknown_identity_is_never_opened() {
    let (entry, model, _) = scyrox_v8s();
    let err =
        CompxDevice::open(virtual_mouse(entry, &model, [0x66, 1, 5]), false, None).unwrap_err();
    assert!(err.to_string().contains("CID 0x66"), "{err}");
}

#[test]
fn erased_flash_is_an_error_and_not_a_made_up_setting() {
    let (entry, model, identity) = scyrox_v8s();
    let mut mouse = virtual_mouse(entry, &model, identity);
    mouse.firmware_mut().flash.clear();
    let mut device = CompxDevice::open(mouse, false, None).unwrap();
    assert!(device.read_pointer_state().is_err());
}

#[test]
fn dry_run_logs_writes_without_sending_them() {
    for (entry, model, identity) in [scyrox_v8s(), pulsar_nordic()] {
        let sink = Arc::new(MemoryPacketSink::default());
        let mouse = virtual_mouse(entry, &model, identity);
        let mut live = CompxDevice::open(mouse, false, None).unwrap();
        let state = live.read_pointer_state().unwrap();

        let mouse = virtual_mouse(entry, &model, identity);
        let mut device = CompxDevice::open(mouse, true, Some(sink)).unwrap();
        call_every_setter(&mut device, &state).unwrap();
        let sent = device.transport().inner().sent_reports();
        assert!(sent.iter().all(|w| w.bytes[1] != command::WRITE_FLASH));
    }
}

#[test]
fn dangerous_commands_are_blocked_before_the_wire() {
    use agnoperiph_transport::PacketValidator;
    for cmd in [0x05, 0x09, 0x0B, 0x0D, 0x13, 0xF0] {
        let frame = encode_frame(cmd, 0, 0, &[]).unwrap();
        assert!(
            validator()
                .validate_outgoing(ReportKind::Output, &frame)
                .is_err()
        );
    }
}

/// Records produced by the reference encoders (see `docs/protocols/compx-report8.md`).
#[test]
fn dpi_records_match_the_reference_encoders() {
    let vectors = include_str!("../fixtures/dpi-vectors.txt");
    let mut checked = 0;
    for line in vectors
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let mut parts = line.split_whitespace();
        let encoding = match parts.next().unwrap() {
            "flat50" => DpiEncoding::Flat50,
            "doubled" => DpiEncoding::Flat50Doubled,
            "3955" => DpiEncoding::Sensor3955,
            "om76" => DpiEncoding::Om76,
            other => panic!("unknown encoding {other}"),
        };
        let dpi = parts.next().unwrap().parse().unwrap();
        let expected = hex::decode(parts.next().unwrap()).unwrap();
        let stage = DpiStage::new(0, agnoperiph_core::DpiValue::new(dpi).unwrap());
        assert_eq!(
            encode_dpi_stage(encoding, &stage).unwrap(),
            expected,
            "{line}"
        );
        assert_eq!(
            decode_dpi_stage(encoding, 0, &expected).unwrap().x.value(),
            dpi,
            "{line}"
        );
        checked += 1;
    }
    assert!(checked > 40);
}
