//! Button table of the CompX firmware, shared by every driver that stores it at flash `0x60`.
//!
//! See `docs/protocols/compx-report8.md` §5 for the record format and its evidence.

use agnoperiph_core::{
    ButtonAction, ButtonBinding, ButtonCapabilities, ButtonId, ButtonSnapshot, CoreError,
    CoreResult, MouseButton,
};

use crate::protocol::{compute_checksum, is_checksum_valid};

pub const TABLE_ADDRESS: u16 = 0x60;
pub const RECORD_LEN: usize = 4;

/// Slots 0 to 5, which every mouse with this table has.
pub const SIX_BUTTONS: &[ButtonId] = &[
    ButtonId::Left,
    ButtonId::Right,
    ButtonId::Middle,
    ButtonId::Back,
    ButtonId::Forward,
    ButtonId::Dpi,
];
/// Ambidextrous Pulsar mice keep the right flank in slots 6 and 7.
pub const EIGHT_BUTTONS: &[ButtonId] = &[
    ButtonId::Left,
    ButtonId::Right,
    ButtonId::Middle,
    ButtonId::Back,
    ButtonId::Forward,
    ButtonId::Dpi,
    ButtonId::RightBack,
    ButtonId::RightFront,
];

const fn slot(button: ButtonId) -> u16 {
    match button {
        ButtonId::Left => 0,
        ButtonId::Right => 1,
        ButtonId::Middle => 2,
        ButtonId::Back => 3,
        ButtonId::Forward => 4,
        ButtonId::Dpi => 5,
        ButtonId::RightBack => 6,
        _ => 7,
    }
}

pub const fn record_address(button: ButtonId) -> u16 {
    TABLE_ADDRESS + slot(button) * 4
}

/// `[class, value]` of each action. The second value byte is always zero.
const CODES: [(ButtonAction, [u8; 2]); 13] = [
    (ButtonAction::Disabled, [0x00, 0x00]),
    (ButtonAction::Mouse(MouseButton::Left), [0x01, 0x01]),
    (ButtonAction::Mouse(MouseButton::Right), [0x01, 0x02]),
    (ButtonAction::Mouse(MouseButton::Middle), [0x01, 0x04]),
    (ButtonAction::Mouse(MouseButton::Back), [0x01, 0x08]),
    (ButtonAction::Mouse(MouseButton::Forward), [0x01, 0x10]),
    (ButtonAction::DpiCycle, [0x02, 0x01]),
    (ButtonAction::DpiUp, [0x02, 0x02]),
    (ButtonAction::DpiDown, [0x02, 0x03]),
    (ButtonAction::ScrollLeft, [0x03, 0x01]),
    (ButtonAction::ScrollRight, [0x03, 0x02]),
    (ButtonAction::ScrollUp, [0x0B, 0x01]),
    (ButtonAction::ScrollDown, [0x0B, 0x02]),
];

pub fn encode_record(action: ButtonAction) -> CoreResult<[u8; RECORD_LEN]> {
    let (_, [class, value]) = CODES
        .iter()
        .find(|(known, _)| *known == action)
        .ok_or(CoreError::UnsupportedCapability("button_action"))?;
    Ok([*class, *value, 0, compute_checksum(&[*class, *value])])
}

/// Decodes a record. Shortcuts, macros and other classes become [`ButtonAction::Other`].
pub fn decode_record(record: &[u8]) -> CoreResult<ButtonAction> {
    if record.len() != RECORD_LEN || !is_checksum_valid(record) {
        return Err(CoreError::Protocol(
            "the button table has a bad checksum".to_owned(),
        ));
    }
    Ok(CODES
        .iter()
        .find(|(_, [class, value])| record[..3] == [*class, *value, 0])
        .map_or(ButtonAction::Other, |(action, _)| *action))
}

/// Flash access that the button functions below need from a driver.
pub trait KeyTable {
    fn read_record(&mut self, address: u16) -> CoreResult<Vec<u8>>;
    fn write_record(&mut self, address: u16, record: &[u8; RECORD_LEN]) -> CoreResult<()>;
    fn is_dry_run(&self) -> bool;
}

pub fn read_buttons(
    table: &mut impl KeyTable,
    capabilities: &ButtonCapabilities,
) -> CoreResult<ButtonSnapshot> {
    let bindings = capabilities
        .buttons
        .iter()
        .map(|&button| {
            let record = table.read_record(record_address(button))?;
            Ok(ButtonBinding::new(button, decode_record(&record)?))
        })
        .collect::<CoreResult<Vec<_>>>()?;
    Ok(ButtonSnapshot::new(bindings))
}

/// Writes one record after it checked the whole table, and reads the record back.
pub fn set_button(
    table: &mut impl KeyTable,
    capabilities: &ButtonCapabilities,
    button: ButtonId,
    action: ButtonAction,
) -> CoreResult<()> {
    capabilities.validate(button, action)?;
    let current = read_buttons(table, capabilities)?;
    if current.action(button) == Some(action) {
        return Ok(());
    }
    capabilities.validate_change(&current, button, action)?;
    let record = encode_record(action)?;
    let address = record_address(button);
    table.write_record(address, &record)?;
    if !table.is_dry_run() && table.read_record(address)? != record {
        return Err(CoreError::Protocol(format!(
            "the mouse did not keep the new action of the {}",
            button.label().to_lowercase()
        )));
    }
    Ok(())
}
