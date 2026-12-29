//! Parsing and application of the lighting, key binding and mouse button options.

use agnoperiph_core::{
    Brightness, ButtonAction, ButtonBinding, ButtonId, KeyCode, KeyIndex, Peripheral, RgbColor,
    RgbDirection, RgbEffect, RgbZoneId, RgbZoneState, is_key_usage, key_label,
};
use anyhow::{Context, Result, bail};
use clap::Args;

#[derive(Debug, Args)]
pub struct RgbArgs {
    /// Lighting zone number, as `probe` lists it. Without it, every zone changes.
    #[arg(long)]
    zone: Option<u8>,

    /// Effect: off, static, breathing, spectrum, wave, reactive or `preset:<id>`.
    #[arg(long)]
    effect: Option<String>,

    /// Colour as six hex digits, for example FF8800.
    #[arg(long, value_parser = parse_color)]
    color: Option<RgbColor>,

    /// Brightness in percent.
    #[arg(long)]
    brightness: Option<u8>,

    /// Effect speed (0 to 255).
    #[arg(long)]
    speed: Option<u8>,
}

fn effect_color(effect: RgbEffect) -> Option<RgbColor> {
    match effect {
        RgbEffect::Static { color }
        | RgbEffect::Breathing { color, .. }
        | RgbEffect::Reactive { color, .. }
        | RgbEffect::Preset { color, .. } => Some(color),
        _ => None,
    }
}

fn effect_speed(effect: RgbEffect) -> Option<u8> {
    match effect {
        RgbEffect::Breathing { speed, .. }
        | RgbEffect::SpectrumCycle { speed }
        | RgbEffect::Wave { speed, .. }
        | RgbEffect::Reactive { speed, .. }
        | RgbEffect::Preset { speed, .. } => Some(speed),
        _ => None,
    }
}

fn effect_name(effect: RgbEffect) -> String {
    match effect {
        RgbEffect::Off => "off".to_owned(),
        RgbEffect::Static { .. } => "static".to_owned(),
        RgbEffect::Breathing { .. } => "breathing".to_owned(),
        RgbEffect::SpectrumCycle { .. } => "spectrum".to_owned(),
        RgbEffect::Wave { .. } => "wave".to_owned(),
        RgbEffect::Reactive { .. } => "reactive".to_owned(),
        RgbEffect::Preset { id, .. } => format!("preset:{id}"),
    }
}

impl RgbArgs {
    /// The effect asked for. Options that were left out keep what the zone has now.
    fn effect_for(&self, current: RgbEffect) -> Result<RgbEffect> {
        let color = self
            .color
            .or(effect_color(current))
            .unwrap_or(RgbColor::new(255, 255, 255));
        let speed = self.speed.or(effect_speed(current)).unwrap_or(128);
        let name = self
            .effect
            .as_ref()
            .map_or_else(|| effect_name(current), |name| name.to_lowercase());
        Ok(match name.as_str() {
            "off" => RgbEffect::Off,
            "static" => RgbEffect::Static { color },
            "breathing" => RgbEffect::Breathing { color, speed },
            "spectrum" => RgbEffect::SpectrumCycle { speed },
            "wave" => RgbEffect::Wave {
                speed,
                direction: match current {
                    RgbEffect::Wave { direction, .. } => direction,
                    _ => RgbDirection::LeftToRight,
                },
            },
            "reactive" => RgbEffect::Reactive { color, speed },
            other => {
                let id = other
                    .strip_prefix("preset:")
                    .and_then(|id| id.parse().ok())
                    .with_context(|| format!("unknown lighting effect '{other}'"))?;
                let was_colorful = match current {
                    RgbEffect::Preset { colorful, .. } => colorful,
                    _ => false,
                };
                RgbEffect::Preset {
                    id,
                    color,
                    speed,
                    colorful: was_colorful && self.color.is_none(),
                }
            }
        })
    }

    pub fn apply(&self, peripheral: &mut dyn Peripheral, dry_run: bool) -> Result<()> {
        if self.effect.is_none()
            && self.color.is_none()
            && self.brightness.is_none()
            && self.speed.is_none()
        {
            bail!("give at least one of --effect, --color, --brightness and --speed");
        }
        let rgb = peripheral
            .as_rgb_mut()
            .context("this device has no lighting that AgnoPeriph can set")?;
        let supported = rgb.rgb_capabilities().supported_effects;
        let zones: Vec<RgbZoneState> = rgb
            .read_rgb_state()?
            .zones
            .into_iter()
            .filter(|state| self.zone.is_none_or(|zone| state.zone.value() == zone))
            .collect();
        if zones.is_empty() {
            bail!("this device has no such lighting zone");
        }
        for state in zones {
            let effect = self.effect_for(state.effect)?;
            if !supported.contains(&effect.kind()) {
                bail!("this device does not support that effect");
            }
            let brightness = match self.brightness {
                Some(percent) => Brightness::new(percent)?,
                None => state.brightness,
            };
            rgb.set_zone_effect(state.zone, effect, brightness)?;
            println!(
                "Applied zone {} effect={} brightness={}% (dry_run={dry_run}).",
                state.zone.value(),
                effect_name(effect),
                brightness.percent()
            );
        }
        Ok(())
    }
}

/// Restores one zone from a profile file.
pub fn apply_zone(
    peripheral: &mut dyn Peripheral,
    zone: RgbZoneId,
    effect: RgbEffect,
    brightness: Brightness,
) -> Result<bool> {
    let Some(rgb) = peripheral.as_rgb_mut() else {
        return Ok(false);
    };
    let caps = rgb.rgb_capabilities();
    if !caps.zones.iter().any(|info| info.id == zone)
        || !caps.supported_effects.contains(&effect.kind())
    {
        return Ok(false);
    }
    rgb.set_zone_effect(zone, effect, brightness)?;
    Ok(true)
}

#[derive(Debug, Args)]
pub struct KeymapArgs {
    /// Layer to show or change (zero-based).
    #[arg(long, default_value_t = 0)]
    layer: u8,

    /// Bind a key as `<key index>=<class>:<id>`, class and id in hex (repeatable).
    ///
    /// The key index is `row * 16 + column`. Class 00 is a standard USB key, so `33=00:14`
    /// makes key 33 send Q.
    #[arg(long = "bind", value_parser = parse_binding, value_name = "KEY=CLASS:ID")]
    bindings: Vec<(KeyIndex, KeyCode)>,
}

impl KeymapArgs {
    pub fn apply(&self, peripheral: &mut dyn Peripheral, dry_run: bool) -> Result<()> {
        let keymap = peripheral
            .as_keymap_mut()
            .context("this device has no key bindings that AgnoPeriph can read")?;
        let snapshot = keymap.read_keymap()?;
        let layer = snapshot
            .layers
            .get(usize::from(self.layer))
            .with_context(|| format!("this keyboard has {} layers", snapshot.layers.len()))?;
        if self.bindings.is_empty() {
            for (key, code) in layer
                .iter()
                .enumerate()
                .filter(|(_, code)| (code.class, code.id) != (0, 0))
            {
                println!("{key:>4} = {:02X}:{:02X}", code.class, code.id);
            }
            return Ok(());
        }
        for (key, _) in &self.bindings {
            if usize::from(key.value()) >= layer.len() {
                bail!("key {} is outside this keyboard's layout", key.value());
            }
        }
        for &(key, code) in &self.bindings {
            keymap.set_key_binding(self.layer, key, code)?;
            println!(
                "Applied layer {} key {} = {:02X}:{:02X} (dry_run={dry_run}).",
                self.layer,
                key.value(),
                code.class,
                code.id
            );
        }
        Ok(())
    }
}

/// Assigns mouse buttons, new left clicks first.
pub fn apply_buttons(
    peripheral: &mut dyn Peripheral,
    wanted: &[ButtonBinding],
    dry_run: bool,
) -> Result<()> {
    let controller = peripheral
        .as_buttons_mut()
        .context("this device has no buttons that AgnoPeriph can remap")?;
    let caps = controller.button_capabilities();
    let current = controller.read_buttons()?;
    let mut target = current.clone();
    for binding in wanted {
        caps.validate(binding.button, binding.action)?;
        if current.action(binding.button) == Some(ButtonAction::Other) {
            bail!(
                "the {} holds a macro or another function that only its own software can change",
                binding.button.label().to_lowercase()
            );
        }
        target.set(binding.button, binding.action);
    }
    for change in caps.changes_between(&current, &target)? {
        controller.set_button(change.button, change.action)?;
        println!(
            "Applied {}={} (dry_run={dry_run}).",
            change.button.slug(),
            change.action
        );
    }
    Ok(())
}

pub fn parse_button(input: &str) -> Result<ButtonBinding, String> {
    let (button, action) = input
        .split_once('=')
        .ok_or("use <button>=<action>, for example back=disabled")?;
    let button = ButtonId::from_slug(button.trim()).ok_or_else(|| {
        let known: Vec<&str> = ButtonId::ALL.iter().map(|b| b.slug()).collect();
        format!("unknown button; use one of {}", known.join(", "))
    })?;
    Ok(ButtonBinding::new(button, parse_action(action.trim())?))
}

fn parse_action(input: &str) -> Result<ButtonAction, String> {
    let input = input.to_lowercase();
    if let Some(combination) = input.strip_prefix("key:") {
        return parse_key(combination);
    }
    ButtonAction::named()
        .find(|a| a.slug() == input)
        .ok_or_else(|| {
            let known: Vec<String> = ButtonAction::named().map(ButtonAction::slug).collect();
            format!(
                "unknown action; use one of {}, or key:ctrl+shift+a",
                known.join(", ")
            )
        })
}

/// Parses `ctrl+shift+a`. The last part is the key, by its name on a US keyboard.
fn parse_key(input: &str) -> Result<ButtonAction, String> {
    let (held, key) = match input.rsplit_once('+') {
        // `ctrl++` would be ambiguous; the key itself is called `=`.
        Some((held, key)) if !key.is_empty() => (held, key),
        _ => ("", input),
    };
    let mut modifiers = 0;
    for name in held.split('+').filter(|name| !name.is_empty()) {
        modifiers |= match name {
            "ctrl" => 0x01,
            "shift" => 0x02,
            "alt" => 0x04,
            "win" => 0x08,
            other => return Err(format!("unknown modifier '{other}'")),
        };
    }
    let usage = (0..=u8::MAX)
        .filter(|usage| is_key_usage(*usage))
        .find(|usage| key_label(*usage).to_lowercase() == key)
        .ok_or_else(|| format!("unknown key '{key}'"))?;
    Ok(ButtonAction::Key { modifiers, usage })
}

fn parse_color(input: &str) -> Result<RgbColor, String> {
    let digits = input.trim().trim_start_matches('#');
    let value = u32::from_str_radix(digits, 16)
        .ok()
        .filter(|_| digits.len() == 6);
    let [_, r, g, b] = value
        .ok_or("use six hex digits, for example FF8800")?
        .to_be_bytes();
    Ok(RgbColor::new(r, g, b))
}

fn parse_binding(input: &str) -> Result<(KeyIndex, KeyCode), String> {
    let parse = || {
        let (key, code) = input.split_once('=')?;
        let (class, id) = code.split_once(':')?;
        Some((
            KeyIndex::new(key.trim().parse().ok()?),
            KeyCode::new(
                u8::from_str_radix(class.trim(), 16).ok()?,
                u8::from_str_radix(id.trim(), 16).ok()?,
            ),
        ))
    };
    parse().ok_or_else(|| "use <key index>=<class>:<id>, for example 33=00:14".to_owned())
}

#[cfg(test)]
mod tests {
    use agnoperiph_core::MouseButton;

    use super::*;

    fn args(effect: Option<&str>, color: Option<RgbColor>) -> RgbArgs {
        RgbArgs {
            zone: None,
            effect: effect.map(str::to_owned),
            color,
            brightness: None,
            speed: None,
        }
    }

    #[test]
    fn button_options_name_actions_and_keys() {
        let back = |action| ButtonBinding::new(ButtonId::Back, action);
        assert_eq!(
            parse_button("back=left-click").unwrap(),
            back(ButtonAction::Mouse(MouseButton::Left))
        );
        assert_eq!(
            parse_button("back=volume-up").unwrap(),
            back(ButtonAction::Media(0x00E9))
        );
        assert_eq!(
            parse_button("back=key:ctrl+shift+page up").unwrap(),
            back(ButtonAction::Key {
                modifiers: 0x03,
                usage: 0x4B
            })
        );
        for bad in ["back", "thumb=back", "back=other", "back=key:hyper+a"] {
            assert!(parse_button(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_colour_alone_keeps_the_effect_and_its_speed() {
        let red = RgbColor::new(255, 0, 0);
        let current = RgbEffect::Breathing {
            color: RgbColor::new(0, 0, 255),
            speed: 40,
        };
        assert_eq!(
            args(None, Some(red)).effect_for(current).unwrap(),
            RgbEffect::Breathing {
                color: red,
                speed: 40
            }
        );
        assert!(args(Some("disco"), None).effect_for(current).is_err());
    }

    #[test]
    fn colours_and_key_bindings_are_strict() {
        assert_eq!(parse_color("#FF8800").unwrap(), RgbColor::new(255, 136, 0));
        assert!(parse_color("F80").is_err());
        assert_eq!(
            parse_binding("33=00:14").unwrap(),
            (KeyIndex::new(33), KeyCode::new(0, 0x14))
        );
        assert!(parse_binding("33=14").is_err());
    }
}
