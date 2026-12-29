//! Button assignments on page 3, shared by the XVI and WLmouse drivers.
//!
//! See `docs/protocols/xvi-page-command.md` §6 for the format and its evidence.

use agnoperiph_core::{
    ButtonAction, ButtonBinding, ButtonCapabilities, ButtonId, ButtonSnapshot, CoreError,
    CoreResult, MouseButton, is_key_usage,
};

use crate::protocol::{cmd, page};

/// Data bytes asked for in one read. Every action this driver writes is shorter.
const READ_CAPACITY: u8 = 10;
const HEADER: usize = 5;

mod function {
    pub const DISABLED: u8 = 0;
    pub const MOUSE: u8 = 1;
    pub const KEYBOARD: u8 = 4;
    pub const CONSUMER: u8 = 5;
    pub const DPI: u8 = 7;
}

const CODES: [(ButtonAction, u8, &[u8]); 11] = [
    (ButtonAction::Disabled, function::DISABLED, &[]),
    (
        ButtonAction::Mouse(MouseButton::Left),
        function::MOUSE,
        &[1],
    ),
    (
        ButtonAction::Mouse(MouseButton::Right),
        function::MOUSE,
        &[2],
    ),
    (
        ButtonAction::Mouse(MouseButton::Middle),
        function::MOUSE,
        &[3],
    ),
    (
        ButtonAction::Mouse(MouseButton::Back),
        function::MOUSE,
        &[4],
    ),
    (
        ButtonAction::Mouse(MouseButton::Forward),
        function::MOUSE,
        &[5],
    ),
    (ButtonAction::ScrollUp, function::MOUSE, &[0x10]),
    (ButtonAction::ScrollDown, function::MOUSE, &[0x11]),
    (ButtonAction::DpiUp, function::DPI, &[1]),
    (ButtonAction::DpiDown, function::DPI, &[2]),
    (ButtonAction::DpiCycle, function::DPI, &[6]),
];

pub fn capabilities(buttons: &[ButtonId]) -> ButtonCapabilities {
    let mut actions = ButtonAction::BASIC.to_vec();
    actions.extend([ButtonAction::ScrollUp, ButtonAction::ScrollDown]);
    actions.extend(ButtonAction::media_keys());
    ButtonCapabilities::new(buttons.to_vec(), actions).with_keys(true)
}

const fn wire_id(button: ButtonId) -> u8 {
    match button {
        ButtonId::Left => 1,
        ButtonId::Right => 2,
        ButtonId::Middle => 3,
        ButtonId::Back => 4,
        ButtonId::Forward => 5,
        _ => 0x14,
    }
}

fn encode_action(action: ButtonAction) -> CoreResult<(u8, Vec<u8>)> {
    match action {
        ButtonAction::Media(usage) => Ok((function::CONSUMER, usage.to_be_bytes().to_vec())),
        ButtonAction::Key { modifiers, usage } => Ok((function::KEYBOARD, vec![modifiers, usage])),
        _ => CODES
            .iter()
            .find(|(known, _, _)| *known == action)
            .map(|(_, function, data)| (*function, data.to_vec()))
            .ok_or(CoreError::UnsupportedCapability("button_action")),
    }
}

/// Arguments of the command that assigns `action` to `button`.
pub fn encode_assignment(
    profile: u8,
    button: ButtonId,
    action: ButtonAction,
) -> CoreResult<Vec<u8>> {
    let (function, data) = encode_action(action)?;
    let data_len = u8::try_from(data.len()).unwrap_or(u8::MAX);
    let mut args = vec![profile, wire_id(button), 0, function, data_len];
    args.extend_from_slice(&data);
    Ok(args)
}

fn decode_action(code: u8, data: &[u8]) -> ButtonAction {
    match (code, data) {
        (function::CONSUMER, [high, low]) => {
            let action = ButtonAction::Media(u16::from_be_bytes([*high, *low]));
            if ButtonAction::media_keys().any(|known| known == action) {
                action
            } else {
                ButtonAction::Other
            }
        }
        (function::KEYBOARD, [modifiers, usage]) if is_key_usage(*usage) => ButtonAction::Key {
            modifiers: *modifiers,
            usage: *usage,
        },
        _ => CODES
            .iter()
            .find(|(_, known, bytes)| *known == code && *bytes == data)
            .map_or(ButtonAction::Other, |(action, _, _)| *action),
    }
}

/// One page/command exchange, as `(length, page, command, arguments)`.
pub trait PageAccess {
    fn read(&mut self, length: u8, page: u8, command: u8, args: &[u8]) -> CoreResult<Vec<u8>>;
    fn write(&mut self, length: u8, page: u8, command: u8, args: &[u8]) -> CoreResult<()>;
    fn is_dry_run(&self) -> bool;
}

fn read_button(
    device: &mut impl PageAccess,
    profile: u8,
    button: ButtonId,
) -> CoreResult<ButtonAction> {
    let id = wire_id(button);
    let args = [profile, id, 0, 0xFF, READ_CAPACITY];
    let length = 5 + READ_CAPACITY;
    let reply = device.read(length, page::BUTTONS, cmd::BUTTON | cmd::READ, &args)?;
    // The reply repeats the profile and the button, so a late answer for another one is refused.
    if reply.len() < HEADER || reply[..3] != [profile, id, 0] {
        return Err(CoreError::Protocol(format!(
            "the mouse answered for another button than the {}",
            button.label().to_lowercase()
        )));
    }
    let data = reply.get(HEADER..HEADER + usize::from(reply[4]));
    // A longer record is a macro or another function that does not fit the read.
    Ok(data.map_or(ButtonAction::Other, |data| decode_action(reply[3], data)))
}

pub fn read_buttons(
    device: &mut impl PageAccess,
    profile: u8,
    capabilities: &ButtonCapabilities,
) -> CoreResult<ButtonSnapshot> {
    let bindings = capabilities
        .buttons
        .iter()
        .map(|&button| {
            let action = read_button(device, profile, button)?;
            Ok(ButtonBinding::new(button, action))
        })
        .collect::<CoreResult<Vec<_>>>()?;
    Ok(ButtonSnapshot::new(bindings))
}

/// Writes one assignment after it checked the whole table, and reads the assignment back.
pub fn set_button(
    device: &mut impl PageAccess,
    profile: u8,
    capabilities: &ButtonCapabilities,
    button: ButtonId,
    action: ButtonAction,
) -> CoreResult<()> {
    capabilities.validate(button, action)?;
    let current = read_buttons(device, profile, capabilities)?;
    if current.action(button) == Some(action) {
        return Ok(());
    }
    capabilities.validate_change(&current, button, action)?;
    let args = encode_assignment(profile, button, action)?;
    let length = u8::try_from(args.len()).unwrap_or(u8::MAX);
    device.write(length, page::BUTTONS, cmd::BUTTON, &args)?;
    if !device.is_dry_run() && read_button(device, profile, button)? != action {
        return Err(CoreError::Protocol(format!(
            "the mouse did not keep the new action of the {}",
            button.label().to_lowercase()
        )));
    }
    Ok(())
}
