use super::*;
use agnoperiph_transport::conformance::{call_every_setter, check_pointer_round_trip};
use agnoperiph_transport::{
    HidDeviceDescriptor, PacketValidator, ReportKind, VirtualFirmware, VirtualHidDevice,
    VirtualReply,
};

struct AsusFirmware {
    model: AsusModel,
    /// X and Y of each stage, as stored on the wire.
    stages: Vec<[u16; 2]>,
    colors: Vec<[u8; 3]>,
    fields: [u8; 3],
    active: u8,
    lift_off: u8,
    angle: [u8; 2],
    /// Sleep code, battery warning, battery type and charge effect.
    power: [u8; 4],
    refusals: usize,
    unsaved_writes: usize,
}

impl AsusFirmware {
    fn new(model: AsusModel) -> Self {
        let raw = |dpi: u32| u16::try_from(dpi / model.dpi_step - 1).unwrap();
        let count = usize::from(model.stages);
        Self {
            model,
            stages: [400, 800, 1600, 3200][..count]
                .iter()
                .map(|&dpi| [raw(dpi); 2])
                .collect(),
            colors: (0..model.stages).map(|n| [n + 1, 20, 30]).collect(),
            fields: [3, 2, 0],
            active: 2,
            lift_off: 0,
            angle: [0; 2],
            power: [2, 20, 1, 1],
            refusals: 0,
            unsaved_writes: 0,
        }
    }
}

impl VirtualFirmware for AsusFirmware {
    fn handle(&mut self, kind: ReportKind, report: &[u8]) -> Vec<VirtualReply> {
        assert_eq!(kind, ReportKind::Output);
        assert_eq!((report.len(), report[0]), (PACKET_LEN + 1, 0));
        let request = &report[1..];
        let mut reply = vec![0u8; PACKET_LEN];
        if self.refusals > 0 {
            self.refusals -= 1;
            reply[..2].copy_from_slice(&REFUSED);
            return vec![VirtualReply::Input(reply)];
        }
        reply[..3].copy_from_slice(&request[..3]);
        match (request[0], request[1], request[2]) {
            (0x12, 0x00, _) => {
                reply[11] = self.active;
                reply[14..17].copy_from_slice(&[0x07, 0x00, 0x01]);
            }
            (0x12, 0x04, 0x00) => {
                for (stage, out) in self.stages.iter().zip(reply[4..].chunks_mut(2)) {
                    out.copy_from_slice(&stage[0].to_le_bytes());
                }
                for (ix, value) in self.fields.iter().enumerate() {
                    reply[4 + self.stages.len() * 2 + ix * 2] = *value;
                }
                if self.model.has_sleep_and_angle {
                    let at = 4 + self.stages.len() * 2 + 6;
                    reply[at..at + 2].copy_from_slice(&self.angle);
                }
            }
            (0x12, 0x04, 0x02) => {
                for (axis, out) in self.stages.iter().flatten().zip(reply[4..].chunks_mut(2)) {
                    out.copy_from_slice(&axis.to_le_bytes());
                }
            }
            (0x12, 0x04, 0x03) => {
                for (color, out) in self.colors.iter().zip(reply[4..].chunks_mut(3)) {
                    out.copy_from_slice(color);
                }
            }
            (0x12, 0x06, _) => reply[7] = self.lift_off,
            (0x12, 0x07, _) => {
                (reply[4], reply[9]) = (81, 1);
                [reply[5], reply[6], reply[10], reply[11]] = self.power;
            }
            (0x50, 0x03, _) => self.unsaved_writes = 0,
            (0x51, 0x35, 0xFF) => {
                self.unsaved_writes += 1;
                self.lift_off = request[5];
            }
            (0x51, 0x31, field) => {
                self.unsaved_writes += 1;
                let ix = usize::from(field);
                if field == 9 {
                    self.active = request[4];
                } else if field == 0x0B {
                    assert!(self.model.has_sleep_and_angle);
                    self.angle.copy_from_slice(&request[4..6]);
                } else if ix < self.stages.len() {
                    self.stages[ix] = [u16::from_le_bytes([request[4], request[5]]); 2];
                    self.colors[ix].copy_from_slice(&request[6..9]);
                } else {
                    self.fields[ix - self.stages.len()] = request[4];
                }
            }
            (0x51, 0x37, 0) => {
                assert!(self.model.has_sleep_and_angle);
                self.unsaved_writes += 1;
                self.power = [request[4], request[6], request[7], request[8]];
            }
            other => panic!("the driver sent {other:02X?}"),
        }
        vec![VirtualReply::Input(reply)]
    }
}

fn virtual_mouse(model: AsusModel) -> VirtualHidDevice<AsusFirmware> {
    let path = format!("virtual://asus/{:04X}", model.pid);
    VirtualHidDevice::new(
        HidDeviceDescriptor::new(ASUS_VID, model.pid, USAGE_PAGE, USAGE_ID, 0, path),
        AsusFirmware::new(model),
    )
}

#[test]
fn every_catalogued_mouse_keeps_and_saves_what_the_driver_writes() {
    for &model in MODELS {
        let mut noise = vec![0u8; PACKET_LEN];
        noise[..3].copy_from_slice(&[0x02, 0x04, 0x00]);
        let mouse = virtual_mouse(model).with_notification_noise(noise);
        let mut device = AsusDevice::open(mouse, false, None).unwrap();
        assert_eq!(device.info().firmware_version.as_deref(), Some("1.00.07"));
        check_pointer_round_trip(&mut device);
        let firmware = device.transport().inner().firmware();
        assert_eq!(firmware.unsaved_writes, 0, "{} lost a setting", model.name);
        assert_eq!(firmware.power[1..], [20, 1, 1]);
        if model.has_stage_details {
            let colors: Vec<_> = (0..firmware.model.stages)
                .map(|n| [n + 1, 20, 30])
                .collect();
            assert_eq!(
                firmware.colors, colors,
                "a DPI write changed a stage colour"
            );
        }
    }
}

#[test]
fn battery_is_offered_only_by_wireless_models() {
    let mut device =
        AsusDevice::open(virtual_mouse(lookup_model(0x1B65).unwrap()), false, None).unwrap();
    assert_eq!(device.read_battery().unwrap().percentage, Some(81));
    let device =
        AsusDevice::open(virtual_mouse(lookup_model(0x1910).unwrap()), false, None).unwrap();
    assert!(device.as_battery().is_none());
}

#[test]
fn one_wake_up_refusal_is_retried_and_a_sleeping_mouse_is_not_connected() {
    let model = lookup_model(0x1B65).unwrap();
    let mut mouse = virtual_mouse(model);
    mouse.firmware_mut().refusals = 1;
    assert!(AsusDevice::open(mouse, false, None).is_ok());

    let mut mouse = virtual_mouse(model);
    mouse.firmware_mut().refusals = usize::MAX;
    let err = AsusDevice::open(mouse, false, None).unwrap_err();
    assert!(matches!(err, CoreError::NotConnected(_)), "{err}");
}

#[test]
fn dry_run_logs_writes_without_sending_them() {
    let mouse = virtual_mouse(lookup_model(0x1845).unwrap());
    let mut device = AsusDevice::open(mouse, true, None).unwrap();
    let state = device.read_pointer_state().unwrap();
    call_every_setter(&mut device, &state).unwrap();
    let sent = device.transport().inner().sent_reports();
    assert!(sent.iter().all(|report| report.bytes[1] == 0x12));
}

#[test]
fn frames_match_the_reference_bytes() {
    let model = lookup_model(0x1B63).unwrap();
    // `asusSetDpiRequest(harpeAceMini, 1, 1600)`: 1600 / 50 - 1 = 31.
    let dpi = agnoperiph_core::DpiValue::new(1600).unwrap();
    assert_eq!(model.encode_dpi(dpi).unwrap(), [31, 0]);
    // `asusSetPollingRateRequest(harpeAceMini, 1000)` writes field 4, index 3.
    assert_eq!(model.write_field(Field::PollingRate), 4);
    assert_eq!(encode_polling_rate(PollingRateHz::Hz1000).unwrap(), 3);
}

#[test]
fn unknown_commands_are_blocked_before_the_wire() {
    for request in [
        [0x50, 0x02, 0x01],
        [0x51, 0x35, 0x01],
        [0x51, 0x21, 0x00],
        [0xB0, 0, 0],
    ] {
        let report = encode_request(&request);
        assert!(
            validator()
                .validate_outgoing(ReportKind::Output, &report)
                .is_err()
        );
    }
}
