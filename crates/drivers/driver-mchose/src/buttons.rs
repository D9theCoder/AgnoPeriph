//! Button records of the MCHOSE V2 and V3 generations.
//!
//! See `docs/protocols/mchose.md` §5 for both formats and their evidence.

use agnoperiph_core::{
    ButtonAction, ButtonCapabilities, ButtonId, CoreError, CoreResult, MouseButton, is_key_usage,
};

/// Order of the records in the V2 config blob.
pub const V2_ORDER: [ButtonId; 6] = [
    ButtonId::Left,
    ButtonId::Middle,
    ButtonId::Right,
    ButtonId::Forward,
    ButtonId::Back,
    ButtonId::Dpi,
];
/// Order of the records in the V3 button table.
pub const V3_ORDER: [ButtonId; 6] = [
    ButtonId::Left,
    ButtonId::Right,
    ButtonId::Middle,
    ButtonId::Forward,
    ButtonId::Back,
    ButtonId::Dpi,
];

pub fn capabilities() -> ButtonCapabilities {
    let mut actions = ButtonAction::BASIC.to_vec();
    actions.extend([ButtonAction::ScrollUp, ButtonAction::ScrollDown]);
    actions.extend(ButtonAction::media_keys());
    ButtonCapabilities::new(ButtonId::ALL[..6].to_vec(), actions).with_keys(true)
}

fn unsupported() -> CoreError {
    CoreError::UnsupportedCapability("button_action")
}

fn known_media(usage: u16) -> ButtonAction {
    let action = ButtonAction::Media(usage);
    if ButtonAction::media_keys().any(|known| known == action) {
        action
    } else {
        ButtonAction::Other
    }
}

fn mouse_action(mask: u8) -> ButtonAction {
    MouseButton::from_bitmask(mask).map_or(ButtonAction::Other, ButtonAction::Mouse)
}

mod v2_type {
    pub const DEFAULT: u8 = 0;
    pub const MOUSE: u8 = 1;
    pub const KEYBOARD: u8 = 2;
    pub const MEDIA: u8 = 3;
    pub const DPI: u8 = 5;
    pub const DISABLED: u8 = 9;
}

/// Returns the record type and its three value bytes.
pub fn encode_v2(action: ButtonAction) -> CoreResult<(u8, [u8; 3])> {
    Ok(match action {
        ButtonAction::Disabled => (v2_type::DISABLED, [0xFF; 3]),
        ButtonAction::Mouse(button) => (v2_type::MOUSE, [button.bitmask(), 0, 0]),
        ButtonAction::ScrollUp => (v2_type::MOUSE, [0, 0x02, 0]),
        ButtonAction::ScrollDown => (v2_type::MOUSE, [0, 0xFE, 0]),
        ButtonAction::DpiCycle => (v2_type::DPI, [1, 0, 0]),
        ButtonAction::DpiUp => (v2_type::DPI, [2, 0, 0]),
        ButtonAction::DpiDown => (v2_type::DPI, [3, 0, 0]),
        ButtonAction::Media(usage) => {
            let [high, low] = usage.to_be_bytes();
            if high != 0 {
                return Err(unsupported());
            }
            (v2_type::MEDIA, [low, 0, 0])
        }
        ButtonAction::Key { modifiers, usage } => (v2_type::KEYBOARD, [modifiers, usage, 0]),
        _ => return Err(unsupported()),
    })
}

pub fn decode_v2(button: ButtonId, record: &[u8]) -> ButtonAction {
    let &[header, a, b, c] = record else {
        return ButtonAction::Other;
    };
    match (header & 0x0F, [a, b, c]) {
        (v2_type::DEFAULT, _) => button.default_action(),
        (v2_type::DISABLED, _) => ButtonAction::Disabled,
        (v2_type::MOUSE, [0, 0x02, 0]) => ButtonAction::ScrollUp,
        (v2_type::MOUSE, [0, 0xFE, 0]) => ButtonAction::ScrollDown,
        (v2_type::MOUSE, [mask, 0, 0]) => mouse_action(mask),
        (v2_type::DPI, [1, 0, 0]) => ButtonAction::DpiCycle,
        (v2_type::DPI, [2, 0, 0]) => ButtonAction::DpiUp,
        (v2_type::DPI, [3, 0, 0]) => ButtonAction::DpiDown,
        (v2_type::MEDIA, [usage, 0, 0]) => known_media(u16::from(usage)),
        (v2_type::KEYBOARD, [modifiers, usage, 0]) if is_key_usage(usage) => {
            ButtonAction::Key { modifiers, usage }
        }
        _ => ButtonAction::Other,
    }
}

mod v3_type {
    pub const MOUSE: u8 = 0x00;
    pub const DPI: u8 = 0x01;
    pub const WHEEL: u8 = 0x05;
    pub const KEY: u8 = 0x11;
    pub const SHORTCUT: u8 = 0x13;
    pub const MEDIA: u8 = 0x14;
    pub const DISABLED: u8 = 0xFE;
    /// A new mouse can report this type. Its own software writes [`DISABLED`] instead.
    pub const UNSET: u8 = 0xFF;
}

/// Splits a V3 table into one raw record (type byte and value) per button of [`V3_ORDER`].
///
/// The type decides how long a record is, so a table that ends early is refused as a whole.
pub fn split_v3(table: &[u8]) -> CoreResult<Vec<Vec<u8>>> {
    let mut rest = table;
    V3_ORDER
        .iter()
        .map(|_| {
            let width = match rest.first() {
                Some(0x01 | 0x22) => 3,
                Some(0x23 | 0x24) => 7,
                _ => 2,
            };
            let (record, tail) = rest.split_at_checked(1 + width).ok_or_else(|| {
                CoreError::Protocol("the MCHOSE V3 button table is cut short".to_owned())
            })?;
            rest = tail;
            Ok(record.to_vec())
        })
        .collect()
}

pub fn encode_v3(action: ButtonAction) -> CoreResult<Vec<u8>> {
    Ok(match action {
        ButtonAction::Disabled => vec![v3_type::DISABLED, 0, 0],
        ButtonAction::Mouse(button) => vec![v3_type::MOUSE, button.bitmask(), 0],
        ButtonAction::ScrollUp => vec![v3_type::WHEEL, 0, 0],
        ButtonAction::ScrollDown => vec![v3_type::WHEEL, 1, 0],
        ButtonAction::DpiCycle => vec![v3_type::DPI, 0, 0, 0],
        ButtonAction::DpiUp => vec![v3_type::DPI, 2, 0, 0],
        ButtonAction::DpiDown => vec![v3_type::DPI, 3, 0, 0],
        ButtonAction::Media(usage) => {
            let [low, high] = usage.to_le_bytes();
            vec![v3_type::MEDIA, low, high]
        }
        ButtonAction::Key {
            modifiers: 0,
            usage,
        } => vec![v3_type::KEY, usage, 0],
        // The only record of these that is stored with its high byte first.
        ButtonAction::Key { modifiers, usage } => vec![v3_type::SHORTCUT, modifiers, usage],
        _ => return Err(unsupported()),
    })
}

pub fn decode_v3(button: ButtonId, record: &[u8]) -> ButtonAction {
    match *record {
        [v3_type::DISABLED | v3_type::UNSET, ..] => ButtonAction::Disabled,
        [v3_type::MOUSE, 0, 0] if button == ButtonId::Dpi => ButtonAction::DpiCycle,
        [v3_type::MOUSE, mask, 0] => mouse_action(mask),
        [v3_type::WHEEL, 0, 0] => ButtonAction::ScrollUp,
        [v3_type::WHEEL, 1, 0] => ButtonAction::ScrollDown,
        [v3_type::DPI, 0, 0, 0] => ButtonAction::DpiCycle,
        [v3_type::DPI, 2, 0, 0] => ButtonAction::DpiUp,
        [v3_type::DPI, 3, 0, 0] => ButtonAction::DpiDown,
        [v3_type::MEDIA, low, high] => known_media(u16::from_le_bytes([low, high])),
        [v3_type::KEY, usage, 0] if is_key_usage(usage) => ButtonAction::Key {
            modifiers: 0,
            usage,
        },
        [v3_type::SHORTCUT, modifiers, usage] if is_key_usage(usage) => {
            ButtonAction::Key { modifiers, usage }
        }
        _ => ButtonAction::Other,
    }
}
