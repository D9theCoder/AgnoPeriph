//! Driver checks against the shared Report-8 flash simulator.

use super::*;
use agnoperiph_transport::conformance::{
    call_every_setter, check_button_round_trip, check_pointer_round_trip,
};
use agnoperiph_transport::{HidDeviceDescriptor, VirtualHidDevice};

#[path = "../../driver-compx/test-support/flash_firmware.rs"]
mod flash_firmware;

use flash_firmware::FlashFirmware;

/// 800 DPI on both axes.
const STAGE_800: [u8; 4] = [0x0F, 0x0F, 0x00, 0x37];

fn virtual_mouse(spec: AtkMouseDescriptor) -> VirtualHidDevice<FlashFirmware> {
    let mut firmware = FlashFirmware::new([0; 4], 1, STAGE_800);
    let stage = encode_dpi_stage(spec.sensor, 800, 800);
    firmware.seed(12, &stage);
    firmware.seed(16, &stage);
    VirtualHidDevice::new(
        HidDeviceDescriptor::new(
            spec.vid,
            spec.pid,
            ATK_MOUSE_USAGE_PAGE,
            ATK_MOUSE_USAGE_ID,
            1,
            format!("virtual://{:04X}", spec.pid),
        ),
        firmware,
    )
}

#[test]
fn every_catalogued_mouse_keeps_what_the_driver_writes() {
    for &spec in ATK_MOUSE_DESCRIPTORS {
        let mut device = AtkMouseDevice::open(virtual_mouse(spec), false, None).unwrap();
        check_pointer_round_trip(&mut device);
        if spec.has_button_table() {
            check_button_round_trip(&mut device);
        } else {
            assert!(device.as_buttons_mut().is_none());
        }
    }
}

#[test]
fn dry_run_logs_writes_without_sending_them() {
    let spec = *find_mouse_descriptor(VGN_COMPX_VID, 0xFB56).unwrap();
    let mut device = AtkMouseDevice::open(virtual_mouse(spec), true, None).unwrap();
    let state = device.read_pointer_state().unwrap();
    call_every_setter(&mut device, &state).unwrap();
    let sent = device.transport().inner().sent_reports();
    assert!(sent.iter().all(|report| report.bytes[1] != 0x07));
}
