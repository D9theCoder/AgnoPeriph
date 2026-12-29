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

fn virtual_mouse(product: AtlantisProductProfile) -> VirtualHidDevice<FlashFirmware> {
    let mut firmware = FlashFirmware::new([0; 4], 1, STAGE_800);
    let color = [0xFF, 0x00, 0x00, 0x56];
    firmware.seed(44, &color);
    firmware.seed(48, &color);
    VirtualHidDevice::new(
        HidDeviceDescriptor::new(
            LAMZU_ATLANTIS_VID,
            product.pid,
            LAMZU_ATLANTIS_USAGE_PAGE,
            LAMZU_ATLANTIS_USAGE_ID,
            1,
            format!("virtual://{:04X}", product.pid),
        ),
        firmware,
    )
}

#[test]
fn every_catalogued_mouse_keeps_what_the_driver_writes() {
    for &product in ATLANTIS_PRODUCTS {
        let mut device = LamzuAtlantisDevice::open(virtual_mouse(product), false, None).unwrap();
        check_pointer_round_trip(&mut device);
        check_button_round_trip(&mut device);
    }
}

#[test]
fn dry_run_logs_writes_without_sending_them() {
    let mouse = virtual_mouse(ATLANTIS_PRODUCTS[0]);
    let mut device = LamzuAtlantisDevice::open(mouse, true, None).unwrap();
    let state = device.read_pointer_state().unwrap();
    call_every_setter(&mut device, &state).unwrap();
    let sent = device.transport().inner().sent_reports();
    assert!(sent.iter().all(|report| report.bytes[1] != 0x07));
}

#[test]
fn a_macro_trigger_is_shown_but_never_overwritten() {
    let mut mouse = virtual_mouse(ATLANTIS_PRODUCTS[0]);
    let trigger = [0x06, 0x03, 0x01, 0x4B];
    mouse.firmware_mut().seed(0x6C, &trigger);
    let mut device = LamzuAtlantisDevice::open(mouse, false, None).unwrap();
    let buttons = device.read_buttons().unwrap();
    assert_eq!(buttons.action(ButtonId::Back), Some(ButtonAction::Other));
    assert!(
        device
            .set_button(ButtonId::Back, ButtonAction::DpiUp)
            .is_err()
    );
    let firmware = device.transport().inner().firmware();
    assert_eq!(firmware.read(0x6C, 4), trigger);
}
