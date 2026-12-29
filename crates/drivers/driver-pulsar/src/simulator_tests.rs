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
const STAGE_800: [u8; 4] = [0x4F, 0x4F, 0x00, 0xB7];

fn virtual_mouse() -> VirtualHidDevice<FlashFirmware> {
    VirtualHidDevice::new(
        HidDeviceDescriptor::new(
            PULSAR_VID,
            0x5401,
            PULSAR_USAGE_PAGE,
            PULSAR_USAGE_ID,
            1,
            "virtual://pulsar",
        ),
        FlashFirmware::new([0x57, 0x04, 5, 3], 3, STAGE_800),
    )
}

#[test]
fn the_mouse_keeps_what_the_driver_writes() {
    let mut device = PulsarDevice::open(virtual_mouse(), false, None).unwrap();
    check_pointer_round_trip(&mut device);
    check_button_round_trip(&mut device);
    device.set_sleep_timeout(120).unwrap();
    let firmware = device.transport().inner().firmware();
    assert_eq!(firmware.read(173, 2), [12, 0x49]);
    assert_eq!(firmware.read(183, 2), [12, 0x49]);
}

#[test]
fn dry_run_logs_writes_without_sending_them() {
    let mut device = PulsarDevice::open(virtual_mouse(), true, None).unwrap();
    let state = device.read_pointer_state().unwrap();
    call_every_setter(&mut device, &state).unwrap();
    let sent = device.transport().inner().sent_reports();
    assert!(sent.iter().all(|report| report.bytes[1] != 0x07));
}
