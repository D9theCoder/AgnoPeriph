//! Brand-agnostic behaviour checks for pointer drivers.
//!
//! Run these against a [`VirtualHidDevice`](crate::VirtualHidDevice). They only use the public
//! `Peripheral` traits, so every mouse driver gets the same checks. They panic on a violation.

use agnoperiph_core::{
    ButtonAction, ButtonSnapshot, CoreResult, DebounceMs, DpiStage, DpiValue, Peripheral,
    PointerDevice, PointerSnapshot,
};

fn pointer(device: &mut dyn Peripheral) -> &mut dyn PointerDevice {
    device
        .as_pointer_mut()
        .expect("the driver must expose a pointer")
}

fn read(device: &mut dyn Peripheral) -> PointerSnapshot {
    pointer(device)
        .read_pointer_state()
        .expect("the pointer state must be readable")
}

fn expect_unchanged(device: &mut dyn Peripheral, before: &PointerSnapshot, what: &str) {
    assert_eq!(&read(device), before, "a refused {what} changed the mouse");
}

/// Writes every value the driver advertises and checks that the mouse reports it back, and that
/// nothing else moved. Values the driver refuses must leave the mouse untouched.
pub fn check_pointer_round_trip(device: &mut dyn Peripheral) {
    let caps = pointer(device).pointer_capabilities();
    let mut expected = read(device);
    assert!(!expected.dpi_stages.is_empty(), "no DPI stage was read");
    assert!(
        usize::from(expected.active_dpi_stage) < expected.dpi_stages.len(),
        "the active stage is outside the stage table"
    );

    for &rate in &caps.supported_polling_rates {
        pointer(device)
            .set_polling_rate(rate)
            .unwrap_or_else(|err| panic!("advertised rate {rate} was refused: {err}"));
        expected.polling_rate = rate;
        assert_eq!(read(device), expected, "after setting {rate}");
    }

    for &lod in &caps.supported_lods {
        pointer(device)
            .set_lod(lod)
            .unwrap_or_else(|err| panic!("advertised lift-off {lod} was refused: {err}"));
        expected.lod = Some(lod);
        assert_eq!(read(device), expected, "after setting lift-off {lod}");
    }

    if let Some((min, max)) = caps.debounce_range_ms {
        let mut accepted = 0;
        for ms in min..=max {
            let debounce = DebounceMs::new(ms);
            if pointer(device).set_debounce_ms(debounce).is_ok() {
                accepted += 1;
                expected.debounce_ms = Some(debounce);
                assert_eq!(read(device), expected, "after setting debounce {ms} ms");
            } else {
                expect_unchanged(device, &expected, "debounce");
            }
        }
        assert!(accepted > 1, "no debounce value was accepted");
    }

    for enabled in [true, false, true] {
        if caps.supports_motion_sync {
            pointer(device).set_motion_sync(enabled).unwrap();
            expected.motion_sync = Some(enabled);
            assert_eq!(read(device), expected, "after motion sync {enabled}");
        }
        if caps.supports_angle_snapping {
            pointer(device).set_angle_snapping(enabled).unwrap();
            expected.angle_snapping = Some(enabled);
            assert_eq!(read(device), expected, "after angle snapping {enabled}");
        }
        if caps.supports_ripple_control {
            pointer(device).set_ripple_control(enabled).unwrap();
            expected.ripple_control = Some(enabled);
            assert_eq!(read(device), expected, "after ripple control {enabled}");
        }
    }

    for &seconds in &caps.sleep_options_s {
        pointer(device)
            .set_sleep_timeout(seconds)
            .unwrap_or_else(|err| panic!("advertised sleep {seconds} s was refused: {err}"));
        expected.sleep_timeout_s = Some(seconds);
        assert_eq!(read(device), expected, "after setting sleep {seconds} s");
    }

    if let Some((min, max)) = caps.angle_tuning_range {
        for degrees in (min..=max).chain([0]) {
            pointer(device)
                .set_angle_tuning(degrees)
                .unwrap_or_else(|err| panic!("advertised angle {degrees} was refused: {err}"));
            expected.angle_tuning_deg = Some(degrees);
            assert_eq!(read(device), expected, "after setting angle {degrees}");
        }
    }

    check_dpi(device, expected);
}

/// Assigns every advertised action to every button and checks that only that button changed.
pub fn check_button_round_trip(device: &mut dyn Peripheral) {
    fn read(device: &mut dyn Peripheral) -> ButtonSnapshot {
        device
            .as_buttons_mut()
            .expect("the driver must expose its buttons")
            .read_buttons()
            .expect("the button table must be readable")
    }
    let caps = device
        .as_buttons()
        .expect("the driver must expose its buttons")
        .button_capabilities();
    let original = read(device);
    let listed: Vec<_> = original.bindings.iter().map(|b| b.button).collect();
    assert_eq!(listed, caps.buttons, "the table must list each button once");

    let mut actions = caps.actions.clone();
    if caps.supports_keys {
        actions.extend(
            [(0, 0x04), (0x01, 0x06), (0x05, 0x4C)]
                .map(|(modifiers, usage)| ButtonAction::Key { modifiers, usage }),
        );
    }
    for &button in &caps.buttons {
        for &action in &actions {
            let mut expected = read(device);
            let is_valid = caps.validate_change(&expected, button, action).is_ok();
            let result = device
                .as_buttons_mut()
                .expect("the driver must expose its buttons")
                .set_button(button, action);
            assert_eq!(result.is_ok(), is_valid, "{button} to {action}: {result:?}");
            if is_valid {
                expected.set(button, action);
            }
            assert_eq!(read(device), expected, "after setting {button} to {action}");
        }
        let restore = original.action(button).expect("the button was listed");
        device
            .as_buttons_mut()
            .expect("the driver must expose its buttons")
            .set_button(button, restore)
            .expect("the original action must be accepted");
    }
    assert_eq!(read(device), original);
}

fn check_dpi(device: &mut dyn Peripheral, mut expected: PointerSnapshot) {
    let caps = pointer(device).pointer_capabilities();
    let span = caps.dpi_max - caps.dpi_min;
    // Enough samples to cross every sensor band and every carry between the low and high bytes.
    let samples = (0..=64)
        .map(|n| caps.dpi_min + (span / 64 * n) / caps.dpi_step * caps.dpi_step)
        .chain([caps.dpi_max]);
    let mut accepted = 0;
    for dpi in samples {
        let mut stages = expected.dpi_stages.clone();
        let ix = usize::from(expected.active_dpi_stage);
        stages[ix] = DpiStage::new(expected.active_dpi_stage, DpiValue::new(dpi).unwrap());
        if pointer(device)
            .set_dpi_stages(&stages, expected.active_dpi_stage)
            .is_ok()
        {
            accepted += 1;
            let after = read(device);
            assert_eq!(after.dpi_stages[ix].x.value(), dpi, "active stage DPI");
            assert_eq!(
                after.dpi_stages[ix].effective_y().value(),
                dpi,
                "Y axis DPI"
            );
            for (other, stage) in after
                .dpi_stages
                .iter()
                .enumerate()
                .filter(|(n, _)| *n != ix)
            {
                assert_eq!(
                    stage.x, expected.dpi_stages[other].x,
                    "stage {other} moved while stage {ix} was edited"
                );
            }
            expected = after;
        } else {
            expect_unchanged(device, &expected, "DPI value");
        }
    }
    assert!(accepted >= 8, "only {accepted} DPI samples were accepted");

    for ix in 0..expected.dpi_stages.len() {
        let ix = u8::try_from(ix).unwrap();
        if pointer(device).set_active_dpi_stage(ix).is_ok() {
            expected.active_dpi_stage = ix;
            assert_eq!(read(device), expected, "after selecting stage {ix}");
        } else {
            expect_unchanged(device, &expected, "stage selection");
        }
    }

    let one = [DpiStage::new(0, expected.dpi_stages[0].x)];
    if expected.dpi_stages.len() > 1 && pointer(device).set_dpi_stages(&one, 0).is_ok() {
        let after = read(device);
        assert_eq!(after.dpi_stages.len(), 1, "the stage count did not change");
        assert_eq!(after.active_dpi_stage, 0);
    } else {
        expect_unchanged(device, &expected, "stage count");
    }
}

/// Calls every setter once. Use on a `--dry-run` device, then check that nothing was sent.
pub fn call_every_setter(device: &mut dyn Peripheral, state: &PointerSnapshot) -> CoreResult<()> {
    let caps = pointer(device).pointer_capabilities();
    if let Some(buttons) = device.as_buttons_mut() {
        let last = *buttons
            .button_capabilities()
            .buttons
            .last()
            .expect("a remappable mouse lists its buttons");
        buttons.set_button(last, ButtonAction::DpiUp)?;
    }
    let device = pointer(device);
    device.set_dpi_stages(&state.dpi_stages, state.active_dpi_stage)?;
    device.set_active_dpi_stage(state.active_dpi_stage)?;
    if let Some(&rate) = caps.supported_polling_rates.first() {
        device.set_polling_rate(rate)?;
    }
    if let Some(&lod) = caps.supported_lods.first() {
        device.set_lod(lod)?;
    }
    if let Some((_, max)) = caps.debounce_range_ms {
        device.set_debounce_ms(DebounceMs::new(max))?;
    }
    if caps.supports_motion_sync {
        device.set_motion_sync(true)?;
    }
    if caps.supports_angle_snapping {
        device.set_angle_snapping(true)?;
    }
    if caps.supports_ripple_control {
        device.set_ripple_control(true)?;
    }
    if let Some(&seconds) = caps.sleep_options_s.last() {
        device.set_sleep_timeout(seconds)?;
    }
    if let Some((_, max)) = caps.angle_tuning_range {
        device.set_angle_tuning(max)?;
    }
    Ok(())
}
