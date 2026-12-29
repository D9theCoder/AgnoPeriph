//! Brand-agnostic remapping of physical mouse buttons.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, CoreResult};
use crate::keyboard::MouseButton;

/// Physical button on a mouse body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ButtonId {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Dpi,
    RightBack,
    RightFront,
}

impl ButtonId {
    pub const ALL: [Self; 8] = [
        Self::Left,
        Self::Right,
        Self::Middle,
        Self::Back,
        Self::Forward,
        Self::Dpi,
        Self::RightBack,
        Self::RightFront,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Left => "Left button",
            Self::Right => "Right button",
            Self::Middle => "Middle button",
            Self::Back => "Back button",
            Self::Forward => "Forward button",
            Self::Dpi => "DPI button",
            Self::RightBack => "Right side back button",
            Self::RightFront => "Right side front button",
        }
    }

    /// Stable lowercase name for element ids and command-line arguments.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
            Self::Back => "back",
            Self::Forward => "forward",
            Self::Dpi => "dpi",
            Self::RightBack => "right-back",
            Self::RightFront => "right-front",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|button| button.slug() == slug)
    }

    /// What this button does on a mouse that nobody changed.
    pub const fn default_action(self) -> ButtonAction {
        match self {
            Self::Left => ButtonAction::Mouse(MouseButton::Left),
            Self::Right => ButtonAction::Mouse(MouseButton::Right),
            Self::Middle => ButtonAction::Mouse(MouseButton::Middle),
            Self::Back | Self::RightBack => ButtonAction::Mouse(MouseButton::Back),
            Self::Forward | Self::RightFront => ButtonAction::Mouse(MouseButton::Forward),
            Self::Dpi => ButtonAction::DpiCycle,
        }
    }
}

impl fmt::Display for ButtonId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// USB HID Consumer Page (`0x0C`) usages that a mouse button can send.
const MEDIA_KEYS: [(u16, &str, &str); 7] = [
    (0x00CD, "Play / Pause", "play-pause"),
    (0x00B5, "Next track", "next-track"),
    (0x00B6, "Previous track", "previous-track"),
    (0x00B7, "Stop", "stop"),
    (0x00E9, "Volume up", "volume-up"),
    (0x00EA, "Volume down", "volume-down"),
    (0x00E2, "Mute", "mute"),
];

const MODIFIERS: [(u8, &str); 8] = [
    (0x01, "Ctrl"),
    (0x02, "Shift"),
    (0x04, "Alt"),
    (0x08, "Win"),
    (0x10, "Right Ctrl"),
    (0x20, "Right Shift"),
    (0x40, "Right Alt"),
    (0x80, "Right Win"),
];

/// What a mouse button does when it is pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ButtonAction {
    Disabled,
    Mouse(MouseButton),
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
    DpiCycle,
    DpiUp,
    DpiDown,
    /// Consumer Page usage, such as `0x00E9` for volume up.
    Media(u16),
    /// Keyboard Page usage with a HID modifier bitmask.
    Key {
        modifiers: u8,
        usage: u8,
    },
    /// A function that this app cannot write, such as an onboard macro. It is only ever read.
    Other,
}

impl ButtonAction {
    /// The mouse, DPI and disabled actions that every supported format has.
    pub const BASIC: [Self; 9] = [
        Self::Mouse(MouseButton::Left),
        Self::Mouse(MouseButton::Right),
        Self::Mouse(MouseButton::Middle),
        Self::Mouse(MouseButton::Back),
        Self::Mouse(MouseButton::Forward),
        Self::DpiCycle,
        Self::DpiUp,
        Self::DpiDown,
        Self::Disabled,
    ];

    pub fn media_keys() -> impl Iterator<Item = Self> {
        MEDIA_KEYS.iter().map(|(usage, _, _)| Self::Media(*usage))
    }

    /// Every action that a slug can name: all but keyboard keys and [`Self::Other`].
    pub fn named() -> impl Iterator<Item = Self> {
        Self::BASIC
            .into_iter()
            .chain([
                Self::ScrollUp,
                Self::ScrollDown,
                Self::ScrollLeft,
                Self::ScrollRight,
            ])
            .chain(Self::media_keys())
    }

    /// Stable lowercase name for command-line arguments and element ids.
    pub fn slug(self) -> String {
        match self {
            Self::Disabled => "disabled".to_owned(),
            Self::Mouse(MouseButton::Left) => "left-click".to_owned(),
            Self::Mouse(MouseButton::Right) => "right-click".to_owned(),
            Self::Mouse(MouseButton::Middle) => "middle-click".to_owned(),
            Self::Mouse(MouseButton::Back) => "back".to_owned(),
            Self::Mouse(MouseButton::Forward) => "forward".to_owned(),
            Self::ScrollUp => "scroll-up".to_owned(),
            Self::ScrollDown => "scroll-down".to_owned(),
            Self::ScrollLeft => "scroll-left".to_owned(),
            Self::ScrollRight => "scroll-right".to_owned(),
            Self::DpiCycle => "dpi-cycle".to_owned(),
            Self::DpiUp => "dpi-up".to_owned(),
            Self::DpiDown => "dpi-down".to_owned(),
            Self::Media(usage) => MEDIA_KEYS
                .iter()
                .find(|(known, _, _)| *known == usage)
                .map_or_else(
                    || format!("media-{usage:04x}"),
                    |(_, _, slug)| (*slug).to_owned(),
                ),
            Self::Key { modifiers, usage } => format!("key-{modifiers:02x}-{usage:02x}"),
            Self::Other => "other".to_owned(),
        }
    }
}

impl fmt::Display for ButtonAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => f.write_str("Disabled"),
            Self::Mouse(button) => f.write_str(match button {
                MouseButton::Left => "Left click",
                MouseButton::Right => "Right click",
                MouseButton::Middle => "Middle click",
                MouseButton::Back => "Back",
                MouseButton::Forward => "Forward",
            }),
            Self::ScrollUp => f.write_str("Scroll up"),
            Self::ScrollDown => f.write_str("Scroll down"),
            Self::ScrollLeft => f.write_str("Scroll left"),
            Self::ScrollRight => f.write_str("Scroll right"),
            Self::DpiCycle => f.write_str("Next DPI stage"),
            Self::DpiUp => f.write_str("DPI up"),
            Self::DpiDown => f.write_str("DPI down"),
            Self::Media(usage) => match MEDIA_KEYS.iter().find(|(known, _, _)| known == usage) {
                Some((_, label, _)) => f.write_str(label),
                None => write!(f, "Media key 0x{usage:04X}"),
            },
            Self::Key { modifiers, usage } => {
                for (bit, label) in MODIFIERS {
                    if modifiers & bit != 0 {
                        write!(f, "{label} + ")?;
                    }
                }
                f.write_str(&key_label(*usage))
            }
            Self::Other => f.write_str("Set by other software"),
        }
    }
}

/// Whether `usage` is a Keyboard Page key that every supported button format documents.
pub const fn is_key_usage(usage: u8) -> bool {
    matches!(usage, 0x04..=0x31 | 0x33..=0x63 | 0xE0..=0xE2 | 0xE4..=0xE6)
}

/// Name of a Keyboard Page usage on a US layout.
pub fn key_label(usage: u8) -> String {
    let name = match usage {
        0x04..=0x1D => return char::from(b'A' + (usage - 0x04)).to_string(),
        0x1E..=0x26 => return char::from(b'1' + (usage - 0x1E)).to_string(),
        0x3A..=0x45 => return format!("F{}", usage - 0x39),
        0x27 => "0",
        0x28 => "Enter",
        0x29 => "Esc",
        0x2A => "Backspace",
        0x2B => "Tab",
        0x2C => "Space",
        0x2D => "-",
        0x2E => "=",
        0x2F => "[",
        0x30 => "]",
        0x31 => "\\",
        0x33 => ";",
        0x34 => "'",
        0x35 => "`",
        0x36 => ",",
        0x37 => ".",
        0x38 => "/",
        0x39 => "Caps Lock",
        0x46 => "Print Screen",
        0x47 => "Scroll Lock",
        0x48 => "Pause",
        0x49 => "Insert",
        0x4A => "Home",
        0x4B => "Page Up",
        0x4C => "Delete",
        0x4D => "End",
        0x4E => "Page Down",
        0x4F => "Right Arrow",
        0x50 => "Left Arrow",
        0x51 => "Down Arrow",
        0x52 => "Up Arrow",
        0x53 => "Num Lock",
        0x54 => "Num /",
        0x55 => "Num *",
        0x56 => "Num -",
        0x57 => "Num +",
        0x58 => "Num Enter",
        0x59..=0x61 => return format!("Num {}", usage - 0x58),
        0x62 => "Num 0",
        0x63 => "Num .",
        0xE0 => "Left Ctrl",
        0xE1 => "Left Shift",
        0xE2 => "Left Alt",
        0xE4 => "Right Ctrl",
        0xE5 => "Right Shift",
        0xE6 => "Right Alt",
        _ => return format!("Key 0x{usage:02X}"),
    };
    name.to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ButtonBinding {
    pub button: ButtonId,
    pub action: ButtonAction,
}

impl ButtonBinding {
    pub const fn new(button: ButtonId, action: ButtonAction) -> Self {
        Self { button, action }
    }
}

/// Current action of every button the device can remap.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ButtonSnapshot {
    pub bindings: Vec<ButtonBinding>,
}

impl ButtonSnapshot {
    pub const fn new(bindings: Vec<ButtonBinding>) -> Self {
        Self { bindings }
    }

    pub fn action(&self, button: ButtonId) -> Option<ButtonAction> {
        self.bindings
            .iter()
            .find(|binding| binding.button == button)
            .map(|binding| binding.action)
    }

    pub fn has_action(&self, action: ButtonAction) -> bool {
        self.bindings.iter().any(|binding| binding.action == action)
    }

    /// Sets the action of a button that is already in the snapshot.
    pub fn set(&mut self, button: ButtonId, action: ButtonAction) {
        if let Some(binding) = self.bindings.iter_mut().find(|b| b.button == button) {
            binding.action = action;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ButtonCapabilities {
    /// Buttons that can be remapped. A button the firmware protects is not listed.
    pub buttons: Vec<ButtonId>,
    pub actions: Vec<ButtonAction>,
    /// Whether a button can also send any keyboard key with modifiers.
    pub supports_keys: bool,
}

impl ButtonCapabilities {
    pub const fn new(buttons: Vec<ButtonId>, actions: Vec<ButtonAction>) -> Self {
        Self {
            buttons,
            actions,
            supports_keys: false,
        }
    }

    pub const fn with_keys(mut self, enabled: bool) -> Self {
        self.supports_keys = enabled;
        self
    }

    /// Checks one assignment without looking at the other buttons.
    pub fn validate(&self, button: ButtonId, action: ButtonAction) -> CoreResult<()> {
        if !self.buttons.contains(&button) {
            return Err(CoreError::OutOfRange {
                field: "mouse_button",
                actual: button.to_string(),
                expected: "a button that this mouse can remap".to_owned(),
            });
        }
        let is_offered = match action {
            ButtonAction::Key { usage, .. } => self.supports_keys && is_key_usage(usage),
            _ => self.actions.contains(&action),
        };
        if is_offered {
            Ok(())
        } else {
            Err(CoreError::OutOfRange {
                field: "button_action",
                actual: action.to_string(),
                expected: "an action that this mouse supports".to_owned(),
            })
        }
    }

    /// Checks one assignment against the table that the mouse holds now.
    ///
    /// The last left click must stay, because the user could not click anything to undo it. That
    /// check is not needed when the firmware protects the left button itself. An
    /// [`ButtonAction::Other`] assignment is kept, because this app could not restore it.
    pub fn validate_change(
        &self,
        current: &ButtonSnapshot,
        button: ButtonId,
        action: ButtonAction,
    ) -> CoreResult<()> {
        const LEFT: ButtonAction = ButtonAction::Mouse(MouseButton::Left);
        self.validate(button, action)?;
        if current.action(button) == Some(ButtonAction::Other) {
            return Err(CoreError::Validation(format!(
                "{button} holds a macro or another function that only its own software can change"
            )));
        }
        let mut next = current.clone();
        next.set(button, action);
        let is_left_protected = !self.buttons.contains(&ButtonId::Left);
        if !is_left_protected && current.has_action(LEFT) && !next.has_action(LEFT) {
            return Err(CoreError::Validation(
                "one button must stay on Left click".to_owned(),
            ));
        }
        Ok(())
    }
}

impl ButtonCapabilities {
    /// The assignments that turn `current` into `target`, in a safe order.
    ///
    /// Assignments this mouse can't hold are left out, and so are buttons that hold
    /// [`ButtonAction::Other`]. New left clicks come first, so that the mouse never lacks one
    /// halfway. Fails when the result would have no left click.
    pub fn changes_between(
        &self,
        current: &ButtonSnapshot,
        target: &ButtonSnapshot,
    ) -> CoreResult<Vec<ButtonBinding>> {
        let mut changes: Vec<ButtonBinding> = target
            .bindings
            .iter()
            .copied()
            .filter(|wanted| {
                current
                    .action(wanted.button)
                    .is_some_and(|held| held != wanted.action && held != ButtonAction::Other)
                    && self.validate(wanted.button, wanted.action).is_ok()
            })
            .collect();
        changes.sort_by_key(|change| change.action != ButtonAction::Mouse(MouseButton::Left));
        let mut next = current.clone();
        for change in &changes {
            self.validate_change(&next, change.button, change.action)?;
            next.set(change.button, change.action);
        }
        Ok(changes)
    }
}

/// Capability trait for mice that store button assignments onboard.
pub trait ButtonController: Send + Sync {
    fn button_capabilities(&self) -> ButtonCapabilities;

    /// Performs a read-only query of the button table.
    fn read_buttons(&mut self) -> CoreResult<ButtonSnapshot>;

    fn set_button(&mut self, button: ButtonId, action: ButtonAction) -> CoreResult<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> ButtonSnapshot {
        ButtonSnapshot::new(
            ButtonId::ALL[..6]
                .iter()
                .map(|&id| ButtonBinding::new(id, id.default_action()))
                .collect(),
        )
    }

    fn capabilities() -> ButtonCapabilities {
        ButtonCapabilities::new(ButtonId::ALL[..6].to_vec(), ButtonAction::BASIC.to_vec())
    }

    #[test]
    fn the_last_left_click_cannot_be_removed() {
        let caps = capabilities();
        let mut current = snapshot();
        assert!(
            caps.validate_change(&current, ButtonId::Left, ButtonAction::Disabled)
                .is_err()
        );
        current.set(ButtonId::Back, ButtonAction::Mouse(MouseButton::Left));
        caps.validate_change(&current, ButtonId::Left, ButtonAction::Disabled)
            .unwrap();
    }

    #[test]
    fn an_unknown_assignment_is_never_replaced() {
        let caps = capabilities();
        let mut current = snapshot();
        current.set(ButtonId::Dpi, ButtonAction::Other);
        assert!(
            caps.validate_change(&current, ButtonId::Dpi, ButtonAction::DpiUp)
                .is_err()
        );
        assert!(caps.validate(ButtonId::Dpi, ButtonAction::Other).is_err());
    }

    #[test]
    fn keys_need_the_capability() {
        let copy = ButtonAction::Key {
            modifiers: 0x01,
            usage: 0x06,
        };
        assert_eq!(copy.to_string(), "Ctrl + C");
        assert!(capabilities().validate(ButtonId::Back, copy).is_err());
        capabilities()
            .with_keys(true)
            .validate(ButtonId::Back, copy)
            .unwrap();
        assert!(
            capabilities()
                .validate(ButtonId::RightBack, ButtonAction::DpiUp)
                .is_err()
        );
    }

    #[test]
    fn a_swap_of_left_and_right_never_leaves_the_mouse_without_a_left_click() {
        let caps = ButtonCapabilities::new(
            vec![ButtonId::Left, ButtonId::Right, ButtonId::Back],
            ButtonAction::BASIC.to_vec(),
        );
        let bind = |left, right, back| {
            ButtonSnapshot::new(vec![
                ButtonBinding::new(ButtonId::Left, left),
                ButtonBinding::new(ButtonId::Right, right),
                ButtonBinding::new(ButtonId::Back, back),
            ])
        };
        let left = ButtonAction::Mouse(MouseButton::Left);
        let right = ButtonAction::Mouse(MouseButton::Right);
        let current = bind(left, right, ButtonAction::Other);
        let target = bind(right, left, ButtonAction::Disabled);
        assert_eq!(
            caps.changes_between(&current, &target).unwrap(),
            vec![
                ButtonBinding::new(ButtonId::Right, left),
                ButtonBinding::new(ButtonId::Left, right),
            ]
        );
        let none = bind(right, right, ButtonAction::Other);
        assert!(caps.changes_between(&current, &none).is_err());
    }
}
