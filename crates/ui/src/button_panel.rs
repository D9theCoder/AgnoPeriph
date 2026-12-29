//! Mouse button assignments, rendered for devices that can remap their buttons.

use agnoperiph_core::{ButtonAction, ButtonCapabilities, ButtonId, MouseButton, is_key_usage};
use gpui_kit::component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::*;

use crate::app::AgnoPeriphApp;
use crate::backend::{ButtonState, DeviceSnapshot};
use crate::design::dp;
use crate::draft::{ChangeId, EditKey};
use crate::keycodes::{HID_KEYS, KeyGroup};
use crate::widgets::{device_setting_row, panel, panel_head, segment, segmented};

const LEFT_CLICK: ButtonAction = ButtonAction::Mouse(MouseButton::Left);
const TWO_COLUMN_WIDTH: f32 = 760.0;

/// Modifiers offered next to a keyboard key, as `(HID bit, label)`.
const MODIFIERS: [(u8, &str); 4] = [
    (0x01, "Ctrl"),
    (0x02, "Shift"),
    (0x04, "Alt"),
    (0x08, "Win"),
];

impl AgnoPeriphApp {
    fn stage_button(&mut self, button: ButtonId, action: ButtonAction, cx: &mut Context<Self>) {
        self.edit_draft(
            EditKey::Change(ChangeId::Button(button)),
            false,
            move |draft, _| {
                draft.buttons.insert(button, action);
            },
            cx,
        );
    }

    /// Stages what every button did out of the box, except on buttons that hold a macro.
    fn stage_default_buttons(&mut self, cx: &mut Context<Self>) {
        self.edit_draft(
            EditKey::Bulk,
            false,
            |draft, raw| {
                let Some(state) = raw.buttons.as_ref() else {
                    return;
                };
                draft.buttons = defaults(state).collect();
            },
            cx,
        );
    }
}

/// Default assignments of the buttons that this app may change.
fn defaults(state: &ButtonState) -> impl Iterator<Item = (ButtonId, ButtonAction)> + '_ {
    state
        .snapshot
        .bindings
        .iter()
        .filter(|binding| binding.action != ButtonAction::Other)
        .map(|binding| (binding.button, binding.button.default_action()))
        .filter(|(button, action)| state.capabilities.validate(*button, *action).is_ok())
}

/// The assignments, or `None` on a device without remappable buttons.
pub(crate) fn render(
    app: &AgnoPeriphApp,
    device: &DeviceSnapshot,
    workspace_width: f32,
    cx: &mut Context<AgnoPeriphApp>,
) -> Option<AnyElement> {
    if !device.capabilities.has_buttons() {
        return None;
    }
    let Some(state) = device.buttons.as_ref() else {
        return Some(
            panel("button-panel", cx)
                .child(panel_head("Buttons"))
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child("The button assignments couldn’t be read."),
                )
                .into_any_element(),
        );
    };
    let busy = app.is_busy();
    let saved = app.selected_raw().and_then(|raw| raw.buttons.as_ref());
    let left_clicks = state
        .snapshot
        .bindings
        .iter()
        .filter(|binding| binding.action == LEFT_CLICK)
        .count();
    let rows: Vec<Row> = state
        .snapshot
        .bindings
        .iter()
        .map(|binding| Row {
            button: binding.button,
            action: binding.action,
            is_pending: saved
                .and_then(|s| s.snapshot.action(binding.button))
                .is_some_and(|held| held != binding.action),
            is_only_left_click: binding.action == LEFT_CLICK
                && left_clicks == 1
                && state.capabilities.buttons.contains(&ButtonId::Left),
        })
        .collect();
    let is_default =
        defaults(state).all(|(button, action)| state.snapshot.action(button) == Some(action));

    let columns = if workspace_width >= TWO_COLUMN_WIDTH && rows.len() > 2 {
        let (first, second) = rows.split_at(rows.len().div_ceil(2));
        h_flex()
            .items_start()
            .gap(dp(32.))
            .child(render_rows(first, state, busy, cx).flex_1().min_w_0())
            .child(render_rows(second, state, busy, cx).flex_1().min_w_0())
    } else {
        render_rows(&rows, state, busy, cx)
    };
    Some(
        panel("button-panel", cx)
            .child(
                panel_head("Buttons").child(div().flex_1()).child(
                    Button::new("default-buttons")
                        .ghost()
                        .small()
                        .label("Restore defaults")
                        .disabled(busy || is_default)
                        .on_click(cx.listener(|this, _, _, cx| this.stage_default_buttons(cx))),
                ),
            )
            .child(columns)
            .into_any_element(),
    )
}

#[derive(Debug, Clone, Copy)]
struct Row {
    button: ButtonId,
    action: ButtonAction,
    is_pending: bool,
    is_only_left_click: bool,
}

fn render_rows(
    rows: &[Row],
    state: &ButtonState,
    busy: bool,
    cx: &mut Context<AgnoPeriphApp>,
) -> Div {
    let mut list = v_flex();
    for (ix, row) in rows.iter().enumerate() {
        let note: Option<SharedString> = if row.is_only_left_click {
            Some("Give another button Left click first.".into())
        } else if row.action == ButtonAction::Other {
            Some("Holds a macro or a vendor function.".into())
        } else {
            None
        };
        let control = v_flex()
            .items_end()
            .gap(dp(6.))
            .child(action_chooser(*row, &state.capabilities, busy, cx))
            .children(modifier_toggles(*row, busy, cx));
        list = list.child(device_setting_row(
            row.button.label(),
            note,
            control,
            ix == 0,
            row.is_pending,
            cx,
        ));
    }
    list
}

fn action_chooser(
    row: Row,
    capabilities: &ButtonCapabilities,
    busy: bool,
    cx: &mut Context<AgnoPeriphApp>,
) -> impl IntoElement + use<> {
    let app = cx.entity().downgrade();
    let capabilities = capabilities.clone();
    let is_fixed = row.is_only_left_click || row.action == ButtonAction::Other;
    Button::new(SharedString::from(format!(
        "button-action-{}",
        row.button.slug()
    )))
    .outline()
    .h(dp(28.))
    .label(row.action.to_string())
    .accessibility_label(format!("{}: {}", row.button, row.action))
    .dropdown_caret(true)
    .disabled(busy || is_fixed)
    .dropdown_menu(move |menu, window, cx| action_menu(menu, row, &capabilities, &app, window, cx))
}

fn action_menu(
    mut menu: PopupMenu,
    row: Row,
    capabilities: &ButtonCapabilities,
    app: &WeakEntity<AgnoPeriphApp>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Row { button, action, .. } = row;
    let is_media = |a: &ButtonAction| matches!(a, ButtonAction::Media(_));
    let item = move |choice: ButtonAction, app: &WeakEntity<AgnoPeriphApp>| {
        let app = app.clone();
        PopupMenuItem::new(choice.to_string())
            .checked(choice == action)
            .on_click(move |_, _, cx| {
                let _ = app.update(cx, |this, cx| this.stage_button(button, choice, cx));
            })
    };
    for choice in capabilities.actions.iter().filter(|a| !is_media(a)) {
        menu = menu.item(item(*choice, app));
    }
    let media: Vec<ButtonAction> = capabilities
        .actions
        .iter()
        .copied()
        .filter(is_media)
        .collect();
    if media.is_empty() && !capabilities.supports_keys {
        return menu;
    }
    menu = menu.separator();
    if !media.is_empty() {
        let app = app.clone();
        menu = menu.submenu("Media", window, cx, move |mut sub, _, _| {
            for choice in &media {
                sub = sub.item(item(*choice, &app));
            }
            sub
        });
    }
    if capabilities.supports_keys {
        let app = app.clone();
        let modifiers = match action {
            ButtonAction::Key { modifiers, .. } => modifiers,
            _ => 0,
        };
        menu = menu.submenu("Keyboard key", window, cx, move |mut groups, window, cx| {
            for group in KeyGroup::ALL {
                let app = app.clone();
                groups = groups.submenu(group.label(), window, cx, move |mut keys, _, _| {
                    keys = keys.scrollable(true).max_h(px(360.));
                    for key in HID_KEYS
                        .iter()
                        .filter(|key| key.group == group && is_key_usage(key.usage))
                    {
                        let choice = ButtonAction::Key {
                            modifiers,
                            usage: key.usage,
                        };
                        let app = app.clone();
                        keys = keys.item(
                            PopupMenuItem::new(key.name)
                                .checked(choice == action)
                                .on_click(move |_, _, cx| {
                                    let _ = app.update(cx, |this, cx| {
                                        this.stage_button(button, choice, cx);
                                    });
                                }),
                        );
                    }
                    keys
                });
            }
            groups
        });
    }
    menu
}

/// Ctrl, Shift, Alt and Win for a button that sends a keyboard key.
fn modifier_toggles(
    row: Row,
    busy: bool,
    cx: &mut Context<AgnoPeriphApp>,
) -> Option<impl IntoElement + use<>> {
    let ButtonAction::Key { modifiers, usage } = row.action else {
        return None;
    };
    let slug = row.button.slug();
    let mut toggles = segmented(cx).id(SharedString::from(format!("button-modifiers-{slug}")));
    for (bit, label) in MODIFIERS {
        let is_held = modifiers & bit != 0;
        toggles = toggles.child(
            segment(
                Button::new(SharedString::from(format!(
                    "button-modifier-{slug}-{}",
                    label.to_lowercase()
                ))),
                label,
                is_held,
                cx,
            )
            .px(dp(9.))
            .disabled(busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                let next = ButtonAction::Key {
                    modifiers: modifiers ^ bit,
                    usage,
                };
                this.stage_button(row.button, next, cx);
            })),
        );
    }
    Some(toggles)
}
