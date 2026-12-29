//! UI integration tests: the production `AgnoPeriphApp` in a headless window, driven
//! by real pointer events against deterministic peripheral services.

use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agnoperiph::app::{
    FOREGROUND_DEBOUNCE, LOAD_RETRY_INTERVAL, PROCESS_POLL_INTERVAL, READ_BACK_SETTLE,
};
use agnoperiph::backend::{
    ApplyError, DeviceSnapshot, DeviceWarning, MOCK_HITSCAN_ID, MOCK_KEYBOARD_ID, MOCK_MOUSE_ID,
    MOCK_PULSAR_ID, MOCK_RAZER_ID, MOCK_VIA_ID, MOCK_WOOTING_ID, MockPeripheralService,
    PeripheralService, PointerChange, SettingChange, UnavailableDevice,
};
use agnoperiph::device_watch::DEVICE_SCAN_INTERVAL;
use agnoperiph::draft::ChangeId;
use agnoperiph::game_profiles::{DetectedGame, GameSource};
use agnoperiph::key_tester::{LIVE_POLL_INTERVAL, LIVE_RETRY_INTERVAL};
use agnoperiph::quick_presets::QuickPreset;
use agnoperiph::timing::TimingLog;
use agnoperiph::{
    AgnoPeriphApp, AppOptions, KeyboardTab, Route, device_element_id, unavailable_element_id,
};
use agnoperiph_core::{
    BatteryStatus, ButtonAction, ButtonBinding, ButtonId, ButtonSnapshot, ChargingState,
    ConnectionKind, CoreError, CoreResult, DeviceId, KeyCode, KeyIndex, KeyTravelSample,
    LiftOffDistance, MacroActionKind, ModTapBinding, PointerSnapshot, PollingRateHz, ProfileSlot,
    RapidSwitchPair, RgbColor, RgbEffect, ToggleKeyBinding, TravelHundredthsMm,
};
use agnoperiph_transport::{PacketOutcome, PacketTraceEntry};
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    AnyWindowHandle, AppContext, Bounds, ElementId, Entity, Pixels, Point, TestAppContext,
    VisualTestContext, WindowBounds, WindowOptions, WindowVisibility, px, size,
};

/// W on the RS7 matrix (row 2, column 2): owned by the fixture's Rapid Switch pair (W + S).
const KEY_W: u16 = 2 * 16 + 2;
/// S on the RS7 matrix (row 3, column 2): owned by the fixture's Rapid Switch pair (W + S).
const KEY_S: u16 = 3 * 16 + 2;
/// Q on the RS7 matrix (row 2, column 1): regular key, Rapid Trigger off, 1.20 mm actuation.
const KEY_Q: u16 = 2 * 16 + 1;
/// E on the RS7 matrix (row 2, column 3): regular key, Rapid Trigger off, 1.20 mm actuation.
const KEY_E: u16 = 2 * 16 + 3;

fn open_app(
    cx: &mut TestAppContext,
    service: impl PeripheralService + 'static,
) -> (AnyWindowHandle, Entity<AgnoPeriphApp>) {
    open_app_with(cx, service, AppOptions::default())
}

fn open_app_with(
    cx: &mut TestAppContext,
    service: impl PeripheralService + 'static,
    options: AppOptions,
) -> (AnyWindowHandle, Entity<AgnoPeriphApp>) {
    open_shared_app(cx, Arc::new(service), options)
}

/// Like [`open_app_with`], for tests that keep driving the service behind the app.
fn open_shared_app(
    cx: &mut TestAppContext,
    service: Arc<dyn PeripheralService>,
    options: AppOptions,
) -> (AnyWindowHandle, Entity<AgnoPeriphApp>) {
    cx.update(gpui_kit::init);
    let opened = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                // Tall enough that every editor control is on screen without scrolling.
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Point::default(),
                    size(px(1440.), px(3200.)),
                ))),
                ..Default::default()
            },
            cx,
            |window, cx| AgnoPeriphApp::build(service, options, window, cx),
        )
        .expect("open test window")
    });
    settle(cx, opened.0);
    opened
}

/// Lets queued background service calls finish, then renders a fresh frame.
fn settle(cx: &mut TestAppContext, handle: AnyWindowHandle) {
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
}

fn click(cx: &mut TestAppContext, handle: AnyWindowHandle, id: impl Into<ElementId>) {
    let id = id.into();
    cx.update_window(handle, |_, window, cx| window.click(id, cx))
        .unwrap();
    settle(cx, handle);
}

/// Sends the staged edits with the dirty bar's Apply button.
fn apply(cx: &mut TestAppContext, handle: AnyWindowHandle) {
    click(cx, handle, "dirty-apply");
}

fn exists(cx: &mut TestAppContext, handle: AnyWindowHandle, id: impl Into<ElementId>) -> bool {
    let id = id.into();
    cx.update_window(handle, |_, window, _| window.try_find(id).is_some())
        .unwrap()
}

/// Switches the paired-keys panel to another type through its drop-down.
fn pick_paired_type(cx: &mut TestAppContext, handle: AnyWindowHandle, id: &'static str) {
    click(cx, handle, "paired-type");
    click(cx, handle, id);
}

fn key_id(key: u16) -> (&'static str, u64) {
    ("key", u64::from(key))
}

fn keyboard() -> DeviceId {
    DeviceId::new(MOCK_KEYBOARD_ID)
}

fn mouse() -> DeviceId {
    DeviceId::new(MOCK_MOUSE_ID)
}

fn travel(hundredths: u16) -> TravelHundredthsMm {
    TravelHundredthsMm::from_hundredths(hundredths)
}

#[gpui_kit::test]
fn loads_devices_and_switches_capability_editors(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());

    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.devices().len(), 2);
        assert_eq!(app.selected_device_id(), Some(&mouse()));
        assert!(!app.is_loading());
    });
    assert!(exists(cx, handle, device_element_id(&mouse())));
    assert!(exists(cx, handle, device_element_id(&keyboard())));
    // The mouse exposes pointer controls only.
    assert!(exists(cx, handle, ("polling-rate", 1000u64)));
    assert!(exists(cx, handle, ("profile", 0u64)));
    assert!(!exists(cx, handle, key_id(KEY_W)));

    click(cx, handle, device_element_id(&keyboard()));

    cx.update(|cx| assert_eq!(app.read(cx).selected_device_id(), Some(&keyboard())));
    assert!(exists(cx, handle, key_id(KEY_W)));
    assert!(exists(cx, handle, ("preset", 0u64)));
    assert!(!exists(cx, handle, ("polling-rate", 1000u64)));

    click(cx, handle, device_element_id(&mouse()));
    assert!(exists(cx, handle, ("polling-rate", 1000u64)));
    assert!(!exists(cx, handle, key_id(KEY_W)));
}

#[gpui_kit::test]
fn dry_run_is_default_and_writes_are_traced(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());

    cx.update(|cx| assert!(app.read(cx).is_dry_run()));
    let checked = cx
        .update_window(handle, |_, window, _| window.find("dry-run").checked())
        .unwrap();
    assert_eq!(checked, Some(true));

    click(cx, handle, ("polling-rate", 500u64));
    apply(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        let mouse = app.selected_device().unwrap();
        assert!(mouse.is_preview);
        let pointer = mouse.pointer.as_ref().unwrap();
        assert_eq!(pointer.snapshot.polling_rate, PollingRateHz::Hz500);
        let last = app.packets().last().unwrap();
        assert_eq!(last.outcome, PacketOutcome::DryRunSuppressed);
    });

    // Turning dry run off opens a confirmation AlertDialog; cancelling keeps dry run active.
    click(cx, handle, "dry-run");
    assert!(exists(cx, handle, "cancel"));
    click(cx, handle, "cancel");
    cx.update(|cx| assert!(app.read(cx).is_dry_run()));

    // Confirming the dialog reopens devices in live mode and discards the preview.
    click(cx, handle, "dry-run");
    click(cx, handle, "ok");
    cx.update(|cx| {
        let app = app.read(cx);
        assert!(!app.is_dry_run());
        let mouse = app.selected_device().unwrap();
        assert!(!mouse.is_preview);
        let pointer = mouse.pointer.as_ref().unwrap();
        assert_eq!(pointer.snapshot.polling_rate, PollingRateHz::Hz1000);
    });
    // The persistent yellow live-writes warning banner was removed by user request.
    assert!(!exists(cx, handle, "live-writes"));

    click(cx, handle, ("polling-rate", 500u64));
    apply(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        let last = app.packets().last().unwrap();
        assert_eq!(last.outcome, PacketOutcome::Transmitted);
        let pointer = app.selected_device().unwrap().pointer.as_ref().unwrap();
        assert_eq!(pointer.snapshot.polling_rate, PollingRateHz::Hz500);
    });
}

#[gpui_kit::test]
fn edits_actuation_and_rapid_trigger_from_the_key_matrix(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));

    click(cx, handle, key_id(KEY_E));
    cx.update(|cx| assert_eq!(app.read(cx).selected_key(), KeyIndex::new(KEY_E)));

    click(cx, handle, "actuation-inc");
    click(cx, handle, "actuation-inc");
    apply(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        let he = app.selected_device().unwrap().hall_effect.as_ref().unwrap();
        assert_eq!(he.key(KeyIndex::new(KEY_E)).unwrap().actuation, travel(124));
        assert_eq!(he.key(KeyIndex::new(KEY_Q)).unwrap().actuation, travel(120));
        assert_eq!(
            app.packets().last().unwrap().outcome,
            PacketOutcome::DryRunSuppressed
        );
    });

    // Enabling Rapid Trigger on a key that reports 0 mm clamps to the device minimum.
    // Clear first: clicks accumulate, and this covers the single-key write.
    click(cx, handle, "clear-keys");
    click(cx, handle, key_id(KEY_Q));
    click(cx, handle, "rapid-trigger");
    click(cx, handle, "press-sensitivity-inc");
    apply(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.banner(), None);
        let he = app.selected_device().unwrap().hall_effect.as_ref().unwrap();
        let rt = he.key(KeyIndex::new(KEY_Q)).unwrap().rapid_trigger;
        assert!(rt.is_enabled());
        assert_eq!(rt.press_sensitivity, travel(4));
        assert_eq!(rt.release_sensitivity, travel(2));
    });

    // Removing an SOCD pair works via slot-aware clearing.
    let pair_remove = "socd-remove-49-51-x";
    let disabled = cx
        .update_window(handle, |_, window, _| window.find(pair_remove).disabled())
        .unwrap();
    assert_ne!(disabled, Some(true));
    click(cx, handle, pair_remove);
    cx.update(|cx| {
        let app = app.read(cx);
        let he = app.selected_device().unwrap().hall_effect.as_ref().unwrap();
        assert_eq!(he.snapshot.socd_pairs, []);
    });

    // In live mode, "Use for all keys" stages Q's actuation for every key with its own travel;
    // keys owned by the Rapid Switch pair keep the pair's travel.
    click(cx, handle, "dry-run");
    click(cx, handle, "ok");
    // Clicks accumulate, so start a fresh selection before picking Q alone.
    click(cx, handle, "clear-keys");
    click(cx, handle, key_id(KEY_Q));
    click(cx, handle, "actuation-inc");
    click(cx, handle, "actuation-all-keys");
    assert_eq!(key_actuation(cx, &app, KEY_E), 120, "staged, not written");
    apply(cx, handle);
    assert!(
        !exists(cx, handle, "ok"),
        "a partial table needs no flash warning"
    );
    assert_eq!(key_actuation(cx, &app, KEY_E), 122);
    assert_eq!(key_actuation(cx, &app, KEY_Q), 122);
    assert_ne!(key_actuation(cx, &app, KEY_W), 122);
}

#[gpui_kit::test]
fn packet_inspector_toggles_and_clears(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());

    cx.update(|cx| {
        let app = app.read(cx);
        assert!(app.is_inspector_open());
        assert_eq!(app.packets().len(), 4, "a query and a reply per device");
    });
    assert!(exists(cx, handle, ("packet", 1u64)));

    click(cx, handle, "inspector-clear");
    cx.update(|cx| assert_eq!(app.read(cx).packets(), []));
    assert!(!exists(cx, handle, ("packet", 1u64)));

    // The service log is cleared too: the next write is the only frame.
    click(cx, handle, ("profile", 2u64));
    cx.update(|cx| {
        let packets = app.read(cx).packets();
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].outcome, PacketOutcome::DryRunSuppressed);
    });

    click(cx, handle, "inspector-toggle");
    cx.update(|cx| assert!(!app.read(cx).is_inspector_open()));
    assert!(!exists(cx, handle, "inspector-clear"));

    click(cx, handle, "inspector-toggle");
    assert!(exists(cx, handle, "inspector-clear"));
}

/// Mock service that counts how often the app copies the packet log.
struct CountingLogService {
    inner: MockPeripheralService,
    copies: Arc<AtomicUsize>,
}

impl PeripheralService for CountingLogService {
    fn is_dry_run(&self) -> bool {
        self.inner.is_dry_run()
    }

    fn set_dry_run(&self, dry_run: bool) {
        self.inner.set_dry_run(dry_run);
    }

    fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>> {
        self.inner.refresh()
    }

    fn apply(
        &self,
        device: &DeviceId,
        change: SettingChange,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.inner.apply(device, change)
    }

    fn packet_log(&self) -> Vec<PacketTraceEntry> {
        self.copies.fetch_add(1, Ordering::Relaxed);
        self.inner.packet_log()
    }

    fn clear_packet_log(&self) {
        self.inner.clear_packet_log();
    }
}

#[gpui_kit::test]
fn without_dev_tools_the_packet_log_is_never_copied(cx: &mut TestAppContext) {
    let copies = Arc::new(AtomicUsize::new(0));
    let service = CountingLogService {
        inner: MockPeripheralService::new(),
        copies: copies.clone(),
    };
    let options = AppOptions::default().with_dev_tools(false);
    let (handle, app) = open_app_with(cx, service, options);

    click(cx, handle, ("profile", 2u64));
    cx.update(|cx| app.update(cx, AgnoPeriphApp::refresh));
    settle(cx, handle);

    assert_eq!(copies.load(Ordering::Relaxed), 0);
    cx.update(|cx| assert_eq!(app.read(cx).packets(), []));

    // A bug report the user asks for still carries the recorded trace.
    let report = cx.update(|cx| app.read(cx).diagnostic_report());
    assert!(report.contains("Recent HID Packet Trace"));
    assert!(!report.contains("(no HID packets recorded yet)"));
}

#[gpui_kit::test]
fn opening_the_inspector_fetches_the_recent_history(cx: &mut TestAppContext) {
    let copies = Arc::new(AtomicUsize::new(0));
    let service = CountingLogService {
        inner: MockPeripheralService::new(),
        copies: copies.clone(),
    };
    let (handle, app) = open_app(cx, service);

    click(cx, handle, "inspector-toggle");
    let before = copies.load(Ordering::Relaxed);
    click(cx, handle, ("profile", 2u64));
    assert_eq!(copies.load(Ordering::Relaxed), before);
    cx.update(|cx| assert_eq!(app.read(cx).packets(), []));

    click(cx, handle, "inspector-toggle");
    cx.update(|cx| {
        let packets = app.read(cx).packets();
        assert_eq!(packets.len(), 5, "the first scan and the hidden write");
        assert_eq!(packets[4].outcome, PacketOutcome::DryRunSuppressed);
    });
}

#[gpui_kit::test]
fn shows_empty_state_without_devices(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::empty());

    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.devices(), []);
        assert_eq!(app.selected_device_id(), None);
    });
    assert!(exists(cx, handle, "empty-refresh"));
    click(cx, handle, "empty-refresh");
    cx.update(|cx| assert!(!app.read(cx).is_loading()));
}

#[gpui_kit::test]
fn dpi_draft_survives_unrelated_writes_and_keeps_axes_linked(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());

    click(cx, handle, ("dpi-inc", 1u64));
    assert!(exists(cx, handle, "dirty-apply"));

    // Staging a polling rate keeps the pending DPI edit; both go out with one Apply.
    click(cx, handle, ("polling-rate", 500u64));
    cx.update(|cx| assert_eq!(app.read(cx).pending_changes().len(), 2));

    apply(cx, handle);
    assert!(!exists(cx, handle, "dirty-apply"));
    cx.update(|cx| {
        let app = app.read(cx);
        let pointer = app.selected_device().unwrap().pointer.as_ref().unwrap();
        let stage = pointer.snapshot.dpi_stages[1];
        assert_eq!(stage.x.value(), 900);
        assert_eq!(stage.y, None, "a linked stage keeps Y following X");
        assert_eq!(pointer.snapshot.polling_rate, PollingRateHz::Hz500);
    });
}

/// Service wrapper that simulates a failed live write after frames have already been sent,
/// returning a refreshed live snapshot reflecting the hardware's partial update.
struct FailingLiveWriteService {
    inner: MockPeripheralService,
    fail_live_write: Mutex<bool>,
}

impl PeripheralService for FailingLiveWriteService {
    fn is_dry_run(&self) -> bool {
        self.inner.is_dry_run()
    }

    fn set_dry_run(&self, dry_run: bool) {
        self.inner.set_dry_run(dry_run);
    }

    fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>> {
        self.inner.refresh()
    }

    fn apply(
        &self,
        device: &DeviceId,
        change: SettingChange,
    ) -> Result<DeviceSnapshot, ApplyError> {
        let should_fail = !self.inner.is_dry_run() && *self.fail_live_write.lock().unwrap();
        if should_fail {
            // Apply to inner so we get a realistic post-failure re-read showing what landed.
            let partial = self.inner.apply(device, change)?;
            return Err(ApplyError::failed_after_send(
                CoreError::NotConnected("timed out waiting for chunk reply".to_owned()),
                Some(partial),
            ));
        }
        self.inner.apply(device, change)
    }

    fn packet_log(&self) -> Vec<PacketTraceEntry> {
        self.inner.packet_log()
    }

    fn clear_packet_log(&self) {
        self.inner.clear_packet_log();
    }
}

#[gpui_kit::test]
fn failed_live_write_refreshes_view_and_does_not_claim_nothing_was_written(
    cx: &mut TestAppContext,
) {
    let service = FailingLiveWriteService {
        inner: MockPeripheralService::new(),
        fail_live_write: Mutex::new(true),
    };
    let (handle, app) = open_app(cx, service);

    // Enable live mode via the confirmation dialog.
    click(cx, handle, "dry-run");
    click(cx, handle, "ok");

    // Trigger a live polling-rate write that fails after transmitting frames.
    click(cx, handle, ("polling-rate", 500u64));
    apply(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        let banner = app.banner().expect("failed live write must show a banner");
        assert!(
            !banner.message().contains("Nothing was written"),
            "banner must not claim nothing was written after a live failure: {}",
            banner.message()
        );
        assert!(banner.message().contains("refreshed"));
        // The device view reflects the re-read live snapshot.
        let pointer = app.selected_device().unwrap().pointer.as_ref().unwrap();
        assert_eq!(pointer.snapshot.polling_rate, PollingRateHz::Hz500);
    });
}

fn open_tab(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    app: &Entity<AgnoPeriphApp>,
    tab: KeyboardTab,
) {
    let tabs = cx.update(|cx| app.read(cx).keyboard_tabs());
    let index = tabs
        .iter()
        .position(|t| *t == tab)
        .expect("the selected device offers the tab");
    // A lone tab has no bar and is already shown.
    if tabs.len() > 1 {
        cx.update_window(handle, |_, window, cx| {
            window.within("keyboard-tabs").click(index, cx);
        })
        .unwrap();
        settle(cx, handle);
    }
    cx.update(|cx| assert_eq!(app.read(cx).keyboard_tab(), tab));
}

/// Focuses the text input wrapped by `id`, replaces its text and renders.
fn type_into(cx: &mut TestAppContext, handle: AnyWindowHandle, id: &'static str, text: &str) {
    cx.update_window(handle, |_, window, cx| {
        window.within(id).click("input-state", cx);
        window.press("ctrl-a", cx);
        window.press("backspace", cx);
        window.input(text, cx);
    })
    .unwrap();
    settle(cx, handle);
}

fn keyboard_snapshot(cx: &mut TestAppContext, app: &Entity<AgnoPeriphApp>) -> DeviceSnapshot {
    cx.update(|cx| app.read(cx).device(&keyboard()).unwrap().clone())
}

fn zone_effect(snapshot: &DeviceSnapshot, zone: usize) -> RgbEffect {
    snapshot.rgb.as_ref().unwrap().snapshot.zones[zone].effect
}

#[gpui_kit::test]
fn keyboard_tabs_switch_workspaces(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));

    let expected = [
        (KeyboardTab::Triggers, ElementId::from(key_id(KEY_W))),
        (
            KeyboardTab::Keybinds,
            ("keymap-key", u64::from(KEY_W)).into(),
        ),
        (KeyboardTab::Lighting, "rgb-0-preset-0".into()),
        (KeyboardTab::Macros, "save-macros".into()),
        (KeyboardTab::Advanced, "config-win-lock".into()),
    ];
    for (tab, marker) in expected {
        open_tab(cx, handle, &app, tab);
        cx.update(|cx| assert_eq!(app.read(cx).keyboard_tab(), tab));
        assert!(
            exists(cx, handle, marker.clone()),
            "{tab:?} shows {marker:?}"
        );
    }
}

#[gpui_kit::test]
fn lighting_presets_apply_per_zone(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    open_tab(cx, handle, &app, KeyboardTab::Lighting);

    // The Back Lamp lists every preset the keyboard reports.
    let snapshot = keyboard_snapshot(cx, &app);
    let zones = &snapshot.rgb.as_ref().unwrap().capabilities.zones;
    assert_eq!(zones[0].presets.len(), 21);
    assert_eq!(zones[1].presets.len(), 5);
    for preset in &zones[0].presets {
        let id = format!("rgb-0-preset-{}", preset.id);
        assert!(exists(cx, handle, id.clone()), "{id}");
    }
    click(cx, handle, "rgb-0-preset-5");
    apply(cx, handle);
    let snapshot = keyboard_snapshot(cx, &app);
    assert!(matches!(
        zone_effect(&snapshot, 0),
        RgbEffect::Preset { id: 5, .. }
    ));

    // The Logo zone has its own, shorter preset list.
    click(cx, handle, ("rgb-zone", 1u64));
    assert!(exists(cx, handle, "rgb-1-preset-4"));
    assert!(!exists(cx, handle, "rgb-1-preset-5"));
    click(cx, handle, "rgb-1-preset-1");
    apply(cx, handle);
    let snapshot = keyboard_snapshot(cx, &app);
    assert!(matches!(
        zone_effect(&snapshot, 1),
        RgbEffect::Preset { id: 1, .. }
    ));
    assert!(matches!(
        zone_effect(&snapshot, 0),
        RgbEffect::Preset { id: 5, .. }
    ));
}

#[gpui_kit::test]
fn triggers_select_many_keys_and_restore_defaults(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));

    cx.update(|cx| assert!(app.read(cx).selected_keys().is_empty()));

    // Plain clicks accumulate, as in ATK HUB; no modifier is needed.
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, key_id(KEY_Q));
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(
            app.selected_keys().clone(),
            [KeyIndex::new(KEY_Q), KeyIndex::new(KEY_E)].into()
        );
        assert_eq!(app.selected_key(), KeyIndex::new(KEY_Q));
    });

    // Clicking a selected key removes it; the editor follows a remaining key.
    click(cx, handle, key_id(KEY_Q));
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.selected_keys().clone(), [KeyIndex::new(KEY_E)].into());
        assert_eq!(app.selected_key(), KeyIndex::new(KEY_E));
    });
    click(cx, handle, key_id(KEY_E));
    cx.update(|cx| assert!(app.read(cx).selected_keys().is_empty()));
    assert!(!exists(cx, handle, "actuation-all-keys"));
    assert!(!exists(cx, handle, "actuation-inc"));
    assert!(exists(cx, handle, "actuation-select-all"));
    assert!(is_disabled(cx, handle, "restore-default-keys"));

    click(cx, handle, key_id(KEY_E));
    click(cx, handle, key_id(KEY_Q));
    click(cx, handle, "actuation-inc");
    apply(cx, handle);
    assert_eq!(key_actuation(cx, &app, KEY_E), 122);

    click(cx, handle, "restore-default-keys");
    apply(cx, handle);
    let snapshot = keyboard_snapshot(cx, &app);
    let he = snapshot.hall_effect.as_ref().unwrap();
    for key in [KEY_E, KEY_Q] {
        let config = he.key(KeyIndex::new(key)).unwrap();
        assert_eq!(config.actuation, travel(120));
        assert!(!config.rapid_trigger.is_enabled());
    }

    click(cx, handle, "select-all-keys");
    let total = cx.update(|cx| app.read(cx).selected_keys().len());
    assert!(total > 60, "selected {total} keys");
    click(cx, handle, "clear-keys");
    cx.update(|cx| assert!(app.read(cx).selected_keys().is_empty()));
}

#[gpui_kit::test]
fn keybinds_remap_undo_and_redo(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    open_tab(cx, handle, &app, KeyboardTab::Keybinds);

    let code_of = |snapshot: &DeviceSnapshot| {
        snapshot.keymap.as_ref().unwrap().snapshot.layers[0][usize::from(KEY_Q)]
    };
    let original = code_of(&keyboard_snapshot(cx, &app));

    click(cx, handle, ("keymap-key", u64::from(KEY_Q)));
    click(cx, handle, ("hid-key", 0x1Au64));
    assert_eq!(
        code_of(&keyboard_snapshot(cx, &app)),
        KeyCode::standard(0x1A)
    );

    click(cx, handle, "keymap-undo");
    assert_eq!(code_of(&keyboard_snapshot(cx, &app)), original);
    click(cx, handle, "keymap-redo");
    assert_eq!(
        code_of(&keyboard_snapshot(cx, &app)),
        KeyCode::standard(0x1A)
    );

    // Macro slots have their own category.
    click(cx, handle, "keymap-picker-macro");
    click(cx, handle, ("macro-key", 2u64));
    assert_eq!(
        code_of(&keyboard_snapshot(cx, &app)),
        KeyCode::macro_slot(2)
    );
}

#[gpui_kit::test]
fn macros_edit_steps_and_save(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    open_tab(cx, handle, &app, KeyboardTab::Macros);

    let steps =
        |snapshot: &DeviceSnapshot| snapshot.macros.as_ref().unwrap().slots[1].steps.clone();
    click(cx, handle, ("macro-slot", 1u64));
    click(cx, handle, "add-macro-step");
    click(cx, handle, "add-macro-step");
    click(cx, handle, ("macro-delay-inc", 1u64));
    click(cx, handle, "macro-step-0-down");
    // Nothing is written until Save.
    assert_eq!(steps(&keyboard_snapshot(cx, &app)), []);

    click(cx, handle, "save-macros");
    let saved = steps(&keyboard_snapshot(cx, &app));
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].kind, MacroActionKind::KeyDown);
    assert_eq!(saved[1].delay_ms, 30);
}

/// Stack the heaviest screens must fit in, half of the 1 MiB Windows main thread that
/// renders the window. Unoptimized debug builds once needed more than 1 MiB for the macro
/// editor, so the app overflowed its stack at launch on a mouse with a stored macro.
const RENDER_STACK_BUDGET: usize = 512 * 1024;
const STACK_PROBE_ENV: &str = "AGNO_STACK_PROBE";

#[test]
fn heaviest_screens_render_within_the_main_thread_stack() {
    if std::env::var_os(STACK_PROBE_ENV).is_some() {
        return;
    }
    let screens = [
        "mouse_macro_cycle_times_stage_discard_and_save",
        "macros_edit_steps_and_save",
        "keyboard_tabs_switch_workspaces",
        "via_keyboard_without_hall_effect_lands_on_its_own_tabs",
        "triggers_and_lighting_fit_the_default_window",
        "loads_devices_and_switches_capability_editors",
        "sensor_switches_follow_pointer_capabilities",
        "mouse_with_rgb_has_lighting_on_its_own_tab",
    ];
    // libtest threads honour RUST_MIN_STACK, so the same tests rerun in a child process
    // with the smaller stack; an overflow aborts that process instead of this one.
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(screens)
        .args(["--exact", "--test-threads=1"])
        .env("RUST_MIN_STACK", RENDER_STACK_BUDGET.to_string())
        .env(STACK_PROBE_ENV, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "screens overflowed a {RENDER_STACK_BUDGET}-byte stack or failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(&format!("{} passed", screens.len())),
        "not every screen ran:\n{stdout}"
    );
}

#[gpui_kit::test]
fn mouse_macro_cycle_times_stage_discard_and_save(cx: &mut TestAppContext) {
    use agnoperiph_driver_lamzu::atlantis::{self, Command as LamzuCommand};
    use agnoperiph_driver_lamzu::crystall;

    let (handle, app) = open_app(cx, MockPeripheralService::new());
    cx.update(|cx| {
        assert_eq!(
            app.read(cx).keyboard_tabs(),
            [KeyboardTab::Sensor, KeyboardTab::Macros]
        );
    });
    open_tab(cx, handle, &app, KeyboardTab::Macros);
    assert!(exists(cx, handle, "save-macros"));

    let repeat = |cx: &mut TestAppContext| {
        device_snapshot(cx, &app, &mouse()).macros.unwrap().slots[3].repeat
    };
    let draft_repeat =
        |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).macro_slots()[3].repeat);
    click(cx, handle, ("macro-slot", 3u64));
    assert!(exists(cx, handle, ("macro-repeat-inc", 3u64)));
    assert_eq!(repeat(cx), 3);

    click(cx, handle, ("macro-repeat-inc", 3u64));
    assert_eq!(draft_repeat(cx), 4);
    // The device keeps its value until Save.
    assert_eq!(repeat(cx), 3);
    click(cx, handle, "discard-macros");
    assert_eq!(draft_repeat(cx), 3);

    click(cx, handle, ("macro-repeat-inc", 3u64));
    cx.update(|cx| app.update(cx, AgnoPeriphApp::clear_packets));
    click(cx, handle, "save-macros");
    assert_eq!(repeat(cx), 4);
    let binding = atlantis::encode_request(
        LamzuCommand::WriteFlash,
        crystall::key_slot_address(3).unwrap(),
        &atlantis::seal_field(&crystall::macro_binding(3, 4)),
    )
    .unwrap()
    .to_vec();
    cx.update(|cx| {
        let app = app.read(cx);
        let writes: Vec<_> = app.packets().iter().map(|p| p.bytes.clone()).collect();
        assert_eq!(writes, [binding]);
    });

    // An empty slot cannot store a cycle count, so its stepper waits for a step.
    click(cx, handle, ("macro-slot", 6u64));
    click(cx, handle, ("macro-repeat-inc", 6u64));
    cx.update(|cx| assert_eq!(app.read(cx).macro_slots()[6].repeat, 1));
}

#[gpui_kit::test]
fn mouse_macro_edits_clicks_media_and_pointer_move(cx: &mut TestAppContext) {
    use agnoperiph_core::MouseButton;

    let (handle, app) = open_app(cx, MockPeripheralService::new());
    open_tab(cx, handle, &app, KeyboardTab::Macros);
    let stored = |cx: &mut TestAppContext| device_snapshot(cx, &app, &mouse()).macros.unwrap();

    // Captured `spam click` in slot 5 loads as editable mouse-button steps.
    let slot5 = stored(cx).slots[5].clone();
    assert!(!slot5.is_readonly);
    assert_eq!(slot5.name, "spam click");
    assert_eq!(slot5.steps.len(), 2);
    assert_eq!(slot5.steps[0].kind, MacroActionKind::MouseDown);
    assert_eq!(slot5.steps[0].mouse_button, Some(MouseButton::Left));

    click(cx, handle, ("macro-slot", 5u64));
    assert!(!is_disabled(cx, handle, "add-macro-mouse-step"));
    click(cx, handle, "add-macro-mouse-step");
    click(cx, handle, "add-macro-media-step");
    click(cx, handle, "add-macro-move-step");
    // Step 4 (index 4, id 4) is the MoveXY step; bump X by +1 and Y by -1.
    click(cx, handle, ("macro-move-x-inc", 4u64));
    click(cx, handle, ("macro-move-y-dec", 4u64));
    click(cx, handle, "save-macros");

    let saved = stored(cx).slots[5].steps.clone();
    assert_eq!(saved.len(), 5);
    assert_eq!(saved[2].kind, MacroActionKind::MouseClick);
    assert_eq!(saved[2].mouse_button, Some(MouseButton::Left));
    assert_eq!(saved[3].kind, MacroActionKind::MediaTap);
    assert_eq!(saved[3].consumer_usage, 0x00CD);
    assert_eq!(saved[4].kind, MacroActionKind::PointerMove);
    assert_eq!((saved[4].move_x, saved[4].move_y), (1, -1));
}

#[gpui_kit::test]
fn unsupported_macro_stays_readonly_and_survives_saves(cx: &mut TestAppContext) {
    use agnoperiph_driver_lamzu::crystall;

    let (handle, app) = open_app(cx, MockPeripheralService::new());
    open_tab(cx, handle, &app, KeyboardTab::Macros);
    let stored = |cx: &mut TestAppContext| device_snapshot(cx, &app, &mouse()).macros.unwrap();
    assert!(stored(cx).slots[7].is_readonly);

    click(cx, handle, ("macro-slot", 7u64));
    assert!(is_disabled(cx, handle, "add-macro-step"));
    assert!(is_disabled(cx, handle, "add-macro-mouse-step"));
    assert!(is_disabled(cx, handle, "rename-macro"));
    assert!(!exists(cx, handle, ("macro-repeat-inc", 7u64)));

    // Saving an edit to another slot leaves slot 7's record and trigger alone.
    click(cx, handle, ("macro-slot", 3u64));
    click(cx, handle, ("macro-repeat-inc", 3u64));
    cx.update(|cx| app.update(cx, AgnoPeriphApp::clear_packets));
    click(cx, handle, "save-macros");
    let slot7 = crystall::macro_slot_address(7).unwrap();
    let slot7_end = slot7 + crystall::layout::MACRO_SLOT_STRIDE;
    let key7 = crystall::key_slot_address(7).unwrap();
    cx.update(|cx| {
        let app = app.read(cx);
        assert!(!app.packets().is_empty(), "slot 3 is saved");
        assert!(app.packets().iter().all(|p| {
            let address = u16::from_be_bytes([p.bytes[3], p.bytes[4]]);
            !(slot7..slot7_end).contains(&address) && address != key7
        }));
    });
    let after = stored(cx).slots[7].clone();
    assert!(after.is_readonly && after.name == "Power event" && after.steps.is_empty());
}

#[gpui_kit::test]
fn keyboard_macros_hide_cycle_times(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    open_tab(cx, handle, &app, KeyboardTab::Macros);
    assert!(exists(cx, handle, ("macro-slot", 0u64)));
    assert!(!exists(cx, handle, ("macro-repeat-inc", 0u64)));
}

#[gpui_kit::test]
fn advanced_settings_write_keyboard_config(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    open_tab(cx, handle, &app, KeyboardTab::Advanced);

    click(cx, handle, ("config-rate", 4000u64));
    click(cx, handle, "config-win-lock");
    // Both edits wait as one unsaved keyboard-settings change.
    let snapshot = keyboard_snapshot(cx, &app);
    assert!(!snapshot.keyboard_config.as_ref().unwrap().snapshot.win_lock);
    cx.update(|cx| assert_eq!(app.read(cx).pending_changes().len(), 1));
    apply(cx, handle);
    let snapshot = keyboard_snapshot(cx, &app);
    let config = snapshot.keyboard_config.as_ref().unwrap().snapshot;
    assert_eq!(config.polling_rate, PollingRateHz::Hz4000);
    assert!(config.win_lock);
}

#[gpui_kit::test]
fn calibration_modal_polls_only_while_active(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));

    click(cx, handle, "open-calibration");
    assert!(exists(cx, handle, "calibration-start"));

    click(cx, handle, "calibration-start");
    cx.update(|cx| assert!(app.read(cx).is_calibrating()));
    cx.executor().advance_clock(Duration::from_millis(1600));
    settle(cx, handle);
    let polls = cx.update(|cx| app.read(cx).calibration_polls());
    assert!(polls >= 2, "polled {polls} times");

    click(cx, handle, "calibration-finish");
    cx.update(|cx| assert!(!app.read(cx).is_calibrating()));
    cx.executor().advance_clock(Duration::from_millis(1600));
    settle(cx, handle);
    cx.update(|cx| assert_eq!(app.read(cx).calibration_polls(), polls));

    // Closing the modal mid-run ends calibration and stops polling.
    click(cx, handle, "calibration-start");
    cx.update(|cx| assert!(app.read(cx).is_calibrating()));
    cx.update_window(handle, |_, window, cx| {
        gpui_kit::component::WindowExt::close_dialog(window, cx);
    })
    .unwrap();
    // Let the dialog's exit transition finish so the layer drops the modal view.
    cx.executor().advance_clock(Duration::from_millis(500));
    settle(cx, handle);
    assert!(!exists(cx, handle, "calibration-start"));
    cx.update(|cx| assert!(!app.read(cx).is_calibrating()));
    let after_close = cx.update(|cx| app.read(cx).calibration_polls());
    cx.executor().advance_clock(Duration::from_millis(1600));
    settle(cx, handle);
    cx.update(|cx| assert_eq!(app.read(cx).calibration_polls(), after_close));
}

#[gpui_kit::test]
fn software_presets_rename_and_switch(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));

    click(cx, handle, "rename-preset");
    type_into(cx, handle, "rename-input", "Valorant RT");
    click(cx, handle, "rename-save");
    cx.update(|cx| {
        let name = app
            .read(cx)
            .config()
            .preset_name(&keyboard(), ProfileSlot::new(0));
        assert_eq!(name, "Valorant RT");
    });

    click(cx, handle, ("preset", 2u64));
    cx.update(|cx| assert_eq!(app.read(cx).current_slot(&keyboard()), Some(2)));
}

#[gpui_kit::test]
fn game_profiles_add_rename_and_assign_cross_brand_targets(cx: &mut TestAppContext) {
    let options = AppOptions::default().with_game_discovery(|| {
        vec![DetectedGame::new(
            "Counter-Strike 2",
            "cs2.exe",
            r"C:\Games\cs2\cs2.exe",
            GameSource::Steam,
        )]
    });
    let (handle, app) = open_app_with(cx, MockPeripheralService::new(), options);

    click(cx, handle, "nav-game-profiles");
    cx.update(|cx| assert_eq!(app.read(cx).route(), Route::GameProfiles));

    // The scan runs in the background and lists the injected game.
    click(cx, handle, "scan-games");
    click(cx, handle, "add-detected-cs2.exe");
    let cs2 = cx.update(|cx| app.read(cx).config().game_profiles[0].id.clone());
    assert_eq!(cs2, "counter-strike-2");

    type_into(cx, handle, "manual-game-name", "Valorant");
    type_into(cx, handle, "manual-game-exe", "VALORANT-Win64-Shipping.exe");
    click(cx, handle, "add-manual-game");
    cx.update(|cx| {
        let config = app.read(cx).config();
        assert_eq!(config.game_profiles.len(), 2);
        assert_eq!(
            config.game_profiles[1].exe_name,
            "VALORANT-Win64-Shipping.exe"
        );
    });

    click(cx, handle, "rename-game");
    type_into(cx, handle, "rename-input", "Valorant Ranked");
    click(cx, handle, "rename-save");
    cx.update(|cx| {
        assert_eq!(
            app.read(cx).config().game_profiles[1].name,
            "Valorant Ranked"
        );
    });

    // Cross-brand targets: Lamzu onboard profile 2 and the ATK software preset 4.
    click(cx, handle, format!("target-{}-1", mouse()));
    click(cx, handle, format!("target-{}-3", keyboard()));
    cx.update(|cx| {
        let profile = &app.read(cx).config().game_profiles[1];
        assert_eq!(profile.device_targets.get(mouse().as_str()), Some(&1));
        assert_eq!(profile.device_targets.get(keyboard().as_str()), Some(&3));
    });

    click(cx, handle, "game-profile-default");
    click(cx, handle, format!("target-{}-0", mouse()));
    cx.update(|cx| {
        let defaults = &app.read(cx).config().default_targets;
        assert_eq!(defaults.get(mouse().as_str()), Some(&0));
    });

    // The game starting switches both devices; closing it restores the default.
    let running = HashSet::from(["valorant-win64-shipping.exe".to_owned()]);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.active_game_name(), Some("Valorant Ranked"));
        assert_eq!(app.current_slot(&mouse()), Some(1));
        assert_eq!(app.current_slot(&keyboard()), Some(3));
    });
    app.update(cx, |app, cx| app.handle_running_exes(&HashSet::new(), cx));
    settle(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.active_game_name(), None);
        assert_eq!(app.current_slot(&mouse()), Some(0));
    });
}

fn key_actuation(cx: &mut TestAppContext, app: &Entity<AgnoPeriphApp>, key: u16) -> u16 {
    let snapshot = keyboard_snapshot(cx, app);
    let he = snapshot.hall_effect.as_ref().unwrap();
    he.key(KeyIndex::new(key))
        .unwrap()
        .actuation
        .as_hundredths()
}

#[gpui_kit::test]
fn software_preset_restores_saved_lighting(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    open_tab(cx, handle, &app, KeyboardTab::Lighting);

    // Every confirmed edit auto-saves to the active software preset (no manual Save button).
    assert!(!exists(cx, handle, "save-preset"));
    click(cx, handle, "rgb-0-preset-5");
    apply(cx, handle);
    cx.update(|cx| {
        let saved = &app.read(cx).config().software_profiles[keyboard().as_str()].slots[0].saved;
        assert_ne!(saved.rgb_zones, []);
        assert_eq!(saved.socd_pairs.len(), 1);
    });

    // Switching to an unconfigured preset clears leftover SOCD pairs instead of retaining them.
    click(cx, handle, ("preset", 1u64));
    cx.update(|cx| assert_eq!(app.read(cx).current_slot(&keyboard()), Some(1)));
    assert_eq!(
        keyboard_snapshot(cx, &app)
            .hall_effect
            .unwrap()
            .snapshot
            .socd_pairs,
        Vec::new(),
        "switching to unconfigured preset must clear previous SOCD pairs"
    );
    click(cx, handle, "rgb-0-preset-7");
    apply(cx, handle);
    assert!(matches!(
        zone_effect(&keyboard_snapshot(cx, &app), 0),
        RgbEffect::Preset { id: 7, .. }
    ));

    // Switching back restores both the saved lighting and the saved SOCD pair.
    click(cx, handle, ("preset", 0u64));
    cx.update(|cx| assert_eq!(app.read(cx).current_slot(&keyboard()), Some(0)));
    assert!(matches!(
        zone_effect(&keyboard_snapshot(cx, &app), 0),
        RgbEffect::Preset { id: 5, .. }
    ));
    assert_eq!(
        keyboard_snapshot(cx, &app)
            .hall_effect
            .unwrap()
            .snapshot
            .socd_pairs
            .len(),
        1
    );
}

#[gpui_kit::test]
fn software_preset_auto_saves_per_key_and_clears_unconfigured_pairs(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, "dry-run");
    click(cx, handle, "ok");

    // Tune E actuation on Preset 0 (auto-saves into Preset 0, keeping its SOCD A+D & RS W+S pairs).
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");
    apply(cx, handle);
    let preset0_e = key_actuation(cx, &app, KEY_E);

    // Move to unconfigured Preset 1: SOCD and RS are cleared cleanly, and editing E auto-saves to Preset 1.
    click(cx, handle, ("preset", 1u64));
    let p1_he = keyboard_snapshot(cx, &app).hall_effect.unwrap().snapshot;
    assert_eq!(p1_he.socd_pairs, Vec::new());
    assert_eq!(p1_he.rapid_switch_pairs, Vec::new());
    click(cx, handle, "actuation-inc");
    apply(cx, handle);
    let preset1_e = key_actuation(cx, &app, KEY_E);
    assert_ne!(preset1_e, preset0_e);

    // Switching back via Game Profile restores E's per-key actuation and Preset 0's SOCD & RS pairs
    // without a flash-erase confirmation or lost settings.
    app.update(cx, |app, cx| {
        let id = app.add_game_profile("Valorant", "VALORANT-Win64-Shipping.exe", "", cx);
        app.set_game_target(Some(&id), &keyboard(), Some(0), cx);
    });
    let running = HashSet::from(["valorant-win64-shipping.exe".to_owned()]);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.current_slot(&keyboard()), Some(0));
    });
    assert_eq!(key_actuation(cx, &app, KEY_E), preset0_e);
    let restored = keyboard_snapshot(cx, &app).hall_effect.unwrap().snapshot;
    assert_eq!(restored.socd_pairs.len(), 1);
    assert_eq!(restored.rapid_switch_pairs.len(), 1);
}

#[gpui_kit::test]
fn paired_keys_have_separate_travel_and_rt_and_disable_matrix_selection(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));

    // W/S (RS) and A/D (SOCD) are owned by pairs: clicking them on the trigger map must NOT select
    // them for regular per-key actuation/RT edits (it focuses their paired mode instead), and
    // Select All skips them too.
    for paired in [KEY_W, KEY_S, KEY_A, KEY_D] {
        click(cx, handle, key_id(paired));
    }
    cx.update(|cx| assert!(app.read(cx).selected_keys().is_empty()));

    click(cx, handle, "select-all-keys");
    cx.update(|cx| {
        let sel = app.read(cx).selected_keys();
        for paired in [KEY_A, KEY_D, KEY_W, KEY_S] {
            assert!(!sel.contains(&KeyIndex::new(paired)));
        }
        assert!(sel.contains(&KeyIndex::new(KEY_Q)));
        assert!(sel.contains(&KeyIndex::new(KEY_E)));
    });
    click(cx, handle, "clear-keys");

    // Existing SOCD pair exposes its own independent travel and Rapid Trigger controls.
    let before = keyboard_snapshot(cx, &app)
        .hall_effect
        .unwrap()
        .snapshot
        .socd_pairs[0];
    assert_eq!(before.trigger_point, travel(150));
    assert!(!before.rapid_trigger);

    click(cx, handle, "socd-travel-inc-49-51-p");
    click(cx, handle, "socd-rt-49-51-sw");
    let after = keyboard_snapshot(cx, &app)
        .hall_effect
        .unwrap()
        .snapshot
        .socd_pairs[0];
    assert_eq!(after.trigger_point, travel(152));
    assert!(after.rapid_trigger);

    // Creating a new RS pair on free keys (Q + E) saves its dedicated travel and Rapid Trigger state.
    pick_paired_type(cx, handle, "paired-mode-rs");
    click(cx, handle, "paired-pick-first");
    click(cx, handle, key_id(KEY_Q));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "paired-travel-dec");
    click(cx, handle, "paired-rt");
    click(cx, handle, "paired-add");
    let rs_pairs = keyboard_snapshot(cx, &app)
        .hall_effect
        .unwrap()
        .snapshot
        .rapid_switch_pairs;
    assert_eq!(rs_pairs.len(), 2);
    assert_eq!(rs_pairs[1].trigger_point, travel(148));
    assert!(rs_pairs[1].rapid_trigger);
}

#[gpui_kit::test]
fn pair_actuation_sliders_set_the_pair_travel(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    let he = |cx: &mut TestAppContext| keyboard_snapshot(cx, &app).hall_effect.unwrap().snapshot;

    // A click lands on the middle of the 0.10 to 3.40 mm track.
    click(cx, handle, "socd-travel-49-51-slider");
    let socd = he(cx).socd_pairs[0].trigger_point.as_hundredths();
    assert!((170..=180).contains(&socd), "{socd}");

    pick_paired_type(cx, handle, "paired-mode-rs");
    let rs = he(cx).rapid_switch_pairs[0];
    let id = format!("rs-travel-{}-{}-slider", rs.key_a.value(), rs.key_b.value());
    click(cx, handle, gpui_kit::SharedString::from(id));
    let travel = he(cx).rapid_switch_pairs[0].trigger_point.as_hundredths();
    assert!((170..=180).contains(&travel), "{travel}");

    click(cx, handle, "paired-pick-first");
    click(cx, handle, key_id(KEY_Q));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "paired-travel-slider");
    click(cx, handle, "paired-add");
    let travel = he(cx).rapid_switch_pairs[1].trigger_point.as_hundredths();
    assert!((170..=180).contains(&travel), "{travel}");
}

#[gpui_kit::test]
fn a_disabled_pair_keeps_its_settings_and_frees_its_keys(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, "dry-run");
    click(cx, handle, "ok");
    let he = |cx: &mut TestAppContext| keyboard_snapshot(cx, &app).hall_effect.unwrap().snapshot;

    // With A + D off, the new pair's entry comes first in the panel.
    click(cx, handle, "socd-49-51-enabled");
    assert_eq!(he(cx).socd_pairs, []);

    // Q gets its own travel, then joins a SOCD pair with E.
    click(cx, handle, key_id(KEY_Q));
    click(cx, handle, "actuation-inc");
    apply(cx, handle);
    let own = key_actuation(cx, &app, KEY_Q);
    assert_ne!(own, 120);
    click(cx, handle, "paired-pick-first");
    click(cx, handle, key_id(KEY_Q));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "paired-travel-inc");
    click(cx, handle, "paired-add");
    let pair = he(cx).socd_pairs[0];
    let id = |suffix: &str| ElementId::Name(format!("socd-{KEY_Q}-{KEY_E}-{suffix}").into());
    click(cx, handle, key_id(KEY_Q));
    cx.update(|cx| assert!(!app.read(cx).selected_keys().contains(&KeyIndex::new(KEY_Q))));

    click(cx, handle, id("enabled"));
    assert_eq!(he(cx).socd_pairs, [], "the keyboard drops the pair");
    assert_eq!(
        key_actuation(cx, &app, KEY_Q),
        own,
        "not reset to a default"
    );
    cx.update(|cx| assert_eq!(app.read(cx).banner(), None));

    // Its keys are edited like any other.
    click(cx, handle, "clear-keys");
    click(cx, handle, key_id(KEY_Q));
    click(cx, handle, "actuation-inc");
    apply(cx, handle);
    let edited = key_actuation(cx, &app, KEY_Q);
    assert_ne!(edited, own);

    // It belongs to its preset and survives switching away and back.
    click(cx, handle, ("preset", 1u64));
    assert!(!exists(cx, handle, id("enabled")));
    click(cx, handle, ("preset", 0u64));
    assert!(exists(cx, handle, id("enabled")));

    click(cx, handle, id("enabled"));
    assert_eq!(he(cx).socd_pairs, [pair], "enabled with its old settings");
    click(cx, handle, id("enabled"));
    assert_eq!(key_actuation(cx, &app, KEY_Q), edited);

    // A key taken by another function blocks enabling; removing deletes the pair for good.
    pick_paired_type(cx, handle, "paired-mode-rs");
    click(cx, handle, "paired-pick-first");
    click(cx, handle, key_id(KEY_Q));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "paired-add");
    pick_paired_type(cx, handle, "paired-mode-socd");
    let switch = id("enabled");
    let is_blocked = cx
        .update_window(handle, |_, window, _| window.find(switch).disabled())
        .unwrap();
    assert_eq!(is_blocked, Some(true));
    let remove = format!("socd-remove-{KEY_Q}-{KEY_E}-x");
    click(cx, handle, gpui_kit::SharedString::from(remove));
    assert!(!exists(cx, handle, id("enabled")));
}

fn base_code(cx: &mut TestAppContext, app: &Entity<AgnoPeriphApp>, key: u16) -> KeyCode {
    keyboard_snapshot(cx, app).keymap.unwrap().snapshot.layers[0][usize::from(key)]
}

#[gpui_kit::test]
fn single_key_functions_can_be_disabled_and_give_the_key_back(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, "dry-run");
    click(cx, handle, "ok");

    // The key comes back with the user's own remap, not with the factory binding.
    open_tab(cx, handle, &app, KeyboardTab::Keybinds);
    click(cx, handle, ("keymap-key", u64::from(KEY_Q)));
    click(cx, handle, ("hid-key", 0x1Au64));
    assert_eq!(base_code(cx, &app, KEY_Q), KeyCode::standard(0x1A));
    open_tab(cx, handle, &app, KeyboardTab::Triggers);

    for (mode, id) in [
        ("paired-mode-mt", "mt"),
        ("paired-mode-tgl", "tgl"),
        ("paired-mode-dks", "dks"),
    ] {
        let own = base_code(cx, &app, KEY_Q);
        let switch = ElementId::Name(format!("{id}-{KEY_Q}-enabled").into());
        let remove = ElementId::Name(format!("{id}-remove-{KEY_Q}").into());
        pick_paired_type(cx, handle, mode);
        click(cx, handle, "paired-pick-first");
        click(cx, handle, key_id(KEY_Q));
        click(cx, handle, "paired-add");
        let bound = base_code(cx, &app, KEY_Q);
        assert_ne!(bound, own, "{id} takes the key");

        click(cx, handle, switch.clone());
        assert_eq!(base_code(cx, &app, KEY_Q), own, "{id} gives the key back");
        assert!(exists(cx, handle, switch.clone()), "{id} stays listed");

        click(cx, handle, switch.clone());
        assert_eq!(base_code(cx, &app, KEY_Q), bound, "{id} is back on");

        // Another preset has the plain key; coming back restores the function.
        for _ in 0..3 {
            click(cx, handle, ("preset", 1u64));
            assert_eq!(base_code(cx, &app, KEY_Q), own, "{id} left with its preset");
            click(cx, handle, ("preset", 0u64));
            assert_eq!(base_code(cx, &app, KEY_Q), bound, "{id} returned");
        }

        click(cx, handle, remove);
        assert_eq!(base_code(cx, &app, KEY_Q), own, "{id} removed");
        assert!(!exists(cx, handle, switch));
        cx.update(|cx| assert_eq!(app.read(cx).banner(), None));
    }
}

#[gpui_kit::test]
fn workspace_scrolls_at_the_default_window_size(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let service: Arc<dyn PeripheralService> = Arc::new(MockPeripheralService::new());
    let (handle, _app) = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Point::default(),
                    size(px(1240.), px(820.)),
                ))),
                ..Default::default()
            },
            cx,
            |window, cx| AgnoPeriphApp::build(service, AppOptions::default(), window, cx),
        )
        .expect("open test window")
    });
    settle(cx, handle);
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, key_id(KEY_Q));

    // With dev tools (packet inspector) open at 1240x820, the bottom trigger deck sits below the fold.
    let visible = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, _| {
            window.find("release-sensitivity-inc").visible()
        })
        .unwrap()
    };
    assert!(
        !visible(cx),
        "bottom deck starts below the fold with inspector open"
    );
    cx.update_window(handle, |_, window, cx| {
        window.scroll(
            key_id(KEY_W),
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-4000.))),
            cx,
        );
    })
    .unwrap();
    settle(cx, handle);
    assert!(visible(cx), "precise scrolling reaches the bottom deck");
}

#[gpui_kit::test]
fn reopened_window_rebinds_controls(cx: &mut TestAppContext) {
    let (first, app) = open_app(cx, MockPeripheralService::new());
    click(cx, first, device_element_id(&keyboard()));

    // Closing to the tray drops the window but keeps the app entity alive.
    cx.update_window(first, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    let reopened = cx.update(|cx| {
        let app = app.clone();
        gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
            app.update(cx, |app, cx| app.attach_window(window, cx));
            app
        })
        .expect("reopen window")
        .0
    });
    settle(cx, reopened);

    click(cx, reopened, "rename-preset");
    type_into(cx, reopened, "rename-input", "Tray return");
    click(cx, reopened, "rename-save");
    cx.update(|cx| {
        let name = app
            .read(cx)
            .config()
            .preset_name(&keyboard(), ProfileSlot::new(0));
        assert_eq!(name, "Tray return");
    });
}

/// A on the RS7 matrix (row 3, column 1); the mock pairs it with D in SOCD.
const KEY_A: u16 = 3 * 16 + 1;
/// D on the RS7 matrix (row 3, column 3).
const KEY_D: u16 = 3 * 16 + 3;

fn is_disabled(cx: &mut TestAppContext, handle: AnyWindowHandle, id: &'static str) -> bool {
    cx.update_window(handle, |_, window, _| window.find(id).disabled())
        .unwrap()
        == Some(true)
}

#[gpui_kit::test]
fn advanced_keys_refuse_keys_owned_by_another_function(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    let socd = keyboard_snapshot(cx, &app)
        .hall_effect
        .unwrap()
        .snapshot
        .socd_pairs;
    assert_eq!(socd.len(), 1);
    assert_eq!(
        (socd[0].key_a, socd[0].key_b),
        (KeyIndex::new(KEY_A), KeyIndex::new(KEY_D))
    );

    for mode in [
        "paired-mode-rs",
        "paired-mode-mt",
        "paired-mode-tgl",
        "paired-mode-dks",
    ] {
        pick_paired_type(cx, handle, mode);
        click(cx, handle, "paired-pick-first");
        assert!(exists(cx, handle, "paired-pick-hint"), "{mode} arms a pick");

        // A and D belong to SOCD: the pick is refused and stays armed.
        for taken in [KEY_A, KEY_D] {
            click(cx, handle, key_id(taken));
            assert!(
                exists(cx, handle, "paired-conflict"),
                "{mode} refuses {taken}"
            );
            assert!(exists(cx, handle, "paired-pick-hint"), "{mode} stays armed");
            assert!(is_disabled(cx, handle, "paired-add"), "{mode} cannot add");
            cx.update(|cx| assert!(app.read(cx).selected_keys().is_empty()));
        }

        // A free key is accepted and clears the note.
        click(cx, handle, key_id(KEY_Q));
        assert!(!exists(cx, handle, "paired-conflict"));
        click(cx, handle, "paired-cancel");
    }

    // The backend refuses the same cross-function reuse, whatever the UI does.
    let service = MockPeripheralService::new();
    service.refresh().unwrap();
    let pair = RapidSwitchPair::new(KeyIndex::new(KEY_A), KeyIndex::new(KEY_Q)).unwrap();
    let err = service
        .apply(&keyboard(), SettingChange::RapidSwitch(vec![pair]))
        .expect_err("SOCD key reused by RS");
    assert!(err.rejected_before_send, "{}", err.error);
    assert!(err.error.to_string().contains("SOCD"), "{}", err.error);
    for change in [
        SettingChange::ModTap(ModTapBinding::new(
            0,
            KeyIndex::new(KEY_D),
            (0, 0x2C),
            (0, 0xE1),
            200,
        )),
        SettingChange::ToggleKey(ToggleKeyBinding::new(
            0,
            KeyIndex::new(KEY_A),
            (0, 0x2C),
            200,
        )),
    ] {
        let err = service
            .apply(&keyboard(), change)
            .expect_err("SOCD key reused by MT or TGL");
        assert!(err.error.to_string().contains("SOCD"), "{}", err.error);
    }
}

#[gpui_kit::test]
fn lighting_deck_picks_colors_and_toggles_entry_format(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    open_tab(cx, handle, &app, KeyboardTab::Lighting);
    // Picks stage as unsaved edits; the editors show them, so read the shown values.
    let shown =
        |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).selected_device().unwrap().clone());
    let color = |cx: &mut TestAppContext| match zone_effect(&shown(cx), 0) {
        RgbEffect::Preset { color, .. } => color,
        other => panic!("expected a preset, got {other:?}"),
    };

    // Back Lamp: a single-color preset, then a swatch.
    click(cx, handle, "rgb-0-preset-2");
    click(cx, handle, "rgb-swatch-Blue");
    assert_eq!(color(cx), RgbColor::new(0, 90, 255));

    // The pad's center is half saturation, half value of the same hue.
    click(cx, handle, "rgb-sv-pad");
    let picked = color(cx);
    assert!(picked.b > picked.g && picked.g > picked.r, "{picked}");
    assert!((120..=135).contains(&picked.b), "{picked}");

    // The strip's center is cyan; saturation and value are kept.
    click(cx, handle, "rgb-hue-strip");
    let cyan = color(cx);
    assert!(cyan.g.abs_diff(cyan.b) <= 6 && cyan.r < cyan.g, "{cyan}");

    // HEX is the default entry; RGB swaps in channel steppers that write.
    assert!(exists(cx, handle, "rgb-format-hex"));
    assert!(!exists(cx, handle, ("rgb-channel-inc", 0u64)));
    click(cx, handle, "rgb-format-rgb");
    let before = color(cx);
    click(cx, handle, ("rgb-channel-inc", 0u64));
    assert_eq!(color(cx).r, before.r + 5);

    // Logo Light: full color mode lives in the color column.
    click(cx, handle, ("rgb-zone", 1u64));
    click(cx, handle, "rgb-1-preset-1");
    assert!(!is_disabled(cx, handle, "rgb-colorful"));
    click(cx, handle, "rgb-colorful");
    apply(cx, handle);
    assert!(matches!(
        zone_effect(&keyboard_snapshot(cx, &app), 1),
        RgbEffect::Preset {
            id: 1,
            colorful: true,
            ..
        }
    ));
    assert!(is_disabled(cx, handle, "rgb-swatch-Red"));
}

#[gpui_kit::test]
fn keybinds_offer_verified_extra_keys(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    open_tab(cx, handle, &app, KeyboardTab::Keybinds);
    let code_of = |cx: &mut TestAppContext| {
        keyboard_snapshot(cx, &app)
            .keymap
            .as_ref()
            .unwrap()
            .snapshot
            .layers[0][usize::from(KEY_Q)]
    };

    click(cx, handle, ("keymap-key", u64::from(KEY_Q)));
    // Media & audio and Windows system keys, then backlight and logo light control.
    click(cx, handle, "keymap-picker-lighting");
    for id in [0x7820u64, 0x7E1F] {
        assert!(exists(cx, handle, ("extra-key", id)), "extra key {id:#06X}");
    }
    click(cx, handle, "keymap-picker-media");
    for id in [0x00A8u64, 0x00A9, 0x00B1] {
        assert!(exists(cx, handle, ("extra-key", id)), "extra key {id:#06X}");
    }
    click(cx, handle, ("extra-key", 0x00A8u64));
    assert_eq!(code_of(cx), KeyCode::new(0x00, 0xA8));
    click(cx, handle, ("extra-key", 0x00A9u64));
    assert_eq!(code_of(cx), KeyCode::new(0x00, 0xA9));
    click(cx, handle, "keymap-picker-lighting");
    click(cx, handle, ("extra-key", 0x7820u64));
    assert_eq!(code_of(cx), KeyCode::new(0x78, 0x20));

    // The selected key's restore button puts the printed key back.
    click(cx, handle, "keymap-restore-key");
    assert_eq!(code_of(cx), KeyCode::standard(0x14));
}

#[gpui_kit::test]
fn release_build_options_hide_developer_tools(cx: &mut TestAppContext) {
    let (handle, _app) = open_app_with(
        cx,
        MockPeripheralService::new(),
        AppOptions::default().with_dev_tools(false),
    );
    assert!(exists(cx, handle, "refresh"));
    assert!(!exists(cx, handle, "dry-run"));
    assert!(!exists(cx, handle, "inspector-toggle"));
    assert!(!exists(cx, handle, "inspector-clear"));
}

#[gpui_kit::test]
fn triggers_and_lighting_fit_the_default_window(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let service: Arc<dyn PeripheralService> = Arc::new(MockPeripheralService::new());
    let (handle, app) = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Point::default(),
                    size(px(1240.), px(820.)),
                ))),
                ..Default::default()
            },
            cx,
            |window, cx| {
                AgnoPeriphApp::build(
                    service,
                    AppOptions::default().with_dev_tools(false),
                    window,
                    cx,
                )
            },
        )
        .expect("open test window")
    });
    settle(cx, handle);
    click(cx, handle, device_element_id(&keyboard()));
    settle(cx, handle);
    assert!(
        cx.update(|cx| app.read(cx).has_live_travel()),
        "mock keyboard must report live travel"
    );
    // `visible()` is true for a partly clipped element, so check whole bounds too.
    let on_screen = |cx: &mut TestAppContext, id: ElementId| {
        let found = cx
            .update_window(handle, |_, window, _| window.find(id.clone()))
            .unwrap();
        let bounds = found.bounds();
        assert!(found.visible(), "{id:?} is visible");
        assert!(
            bounds.bottom() <= px(820.) && bounds.right() <= px(1240.),
            "{id:?} lies fully inside the window: {bounds:?}"
        );
    };

    // The matrix, its selection tools, the paired-keys card and the tools below share one screen.
    click(cx, handle, key_id(KEY_Q));
    for id in [
        ElementId::from(key_id(KEY_W)),
        "restore-default-keys".into(),
        "paired-type".into(),
        "socd-remove-49-51-x".into(),
        "socd-rt-49-51-sw".into(),
        "deadzone-top-inc".into(),
        "deadzone-bottom-inc".into(),
        "release-sensitivity-inc".into(),
        "actuation-all-keys".into(),
        "key-tester".into(),
    ] {
        on_screen(cx, id);
    }

    open_tab(cx, handle, &app, KeyboardTab::Lighting);
    for id in [
        ElementId::from("rgb-0-preset-39"),
        "rgb-swatch-White".into(),
        "rgb-format-rgb".into(),
        "rgb-colorful".into(),
        "rgb-preview".into(),
    ] {
        on_screen(cx, id);
    }

    // RGB entry fits its column: the last stepper stays clear of the preview and
    // inside the column the full color switch closes.
    click(cx, handle, "rgb-0-preset-2");
    click(cx, handle, "rgb-format-rgb");
    let bounds = |cx: &mut TestAppContext, id: ElementId| {
        cx.update_window(handle, |_, window, _| window.find(id).bounds())
            .unwrap()
    };
    let last = bounds(cx, ("rgb-channel-inc", 2u64).into());
    let preview = bounds(cx, "rgb-preview".into());
    let switch = bounds(cx, "rgb-colorful".into());
    assert!(!last.intersects(&preview), "{last:?} overlaps {preview:?}");
    assert!(last.right() <= switch.right(), "{last:?} past {switch:?}");
}

#[gpui_kit::test]
fn configured_socd_entry_keeps_remove_clear_of_its_modes(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let service: Arc<dyn PeripheralService> = Arc::new(MockPeripheralService::new());
    let (handle, _app) = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Point::default(),
                    size(px(1240.), px(2400.)),
                ))),
                ..Default::default()
            },
            cx,
            |window, cx| {
                AgnoPeriphApp::build(
                    service,
                    AppOptions::default().with_dev_tools(false),
                    window,
                    cx,
                )
            },
        )
        .expect("open test window")
    });
    settle(cx, handle);
    click(cx, handle, device_element_id(&keyboard()));
    let bounds = |cx: &mut TestAppContext, id: &str| {
        let id = ElementId::Name(id.to_owned().into());
        cx.update_window(handle, |_, window, _| window.find(id).bounds())
            .unwrap()
    };
    let remove = bounds(cx, "socd-remove-49-51-x");
    let card = bounds(cx, "paired-configured");
    for label in ["last", "neutral", "first", "second"] {
        let mode = bounds(cx, &format!("socd-mode-49-51-{label}"));
        assert!(
            !mode.intersects(&remove),
            "{label} {mode:?} overlaps Remove"
        );
        assert!(
            mode.right() <= card.right(),
            "{label} {mode:?} leaves the card"
        );
    }
    assert!(remove.right() <= card.right());
}

struct RecordingSystem {
    notifications: std::sync::Mutex<Vec<(String, String)>>,
    opened: std::sync::Mutex<Vec<String>>,
    launched: std::sync::Mutex<Vec<std::path::PathBuf>>,
}

impl RecordingSystem {
    fn new() -> Self {
        Self {
            notifications: std::sync::Mutex::new(Vec::new()),
            opened: std::sync::Mutex::new(Vec::new()),
            launched: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn take(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.notifications.lock().unwrap())
    }

    fn take_opened(&self) -> Vec<String> {
        std::mem::take(&mut *self.opened.lock().unwrap())
    }

    fn take_launched(&self) -> Vec<std::path::PathBuf> {
        std::mem::take(&mut *self.launched.lock().unwrap())
    }
}

impl agnoperiph::system::SystemIntegration for RecordingSystem {
    fn set_start_with_windows(&self, _enabled: bool, _minimized: bool) -> Result<(), String> {
        Ok(())
    }

    fn is_start_with_windows_enabled(&self) -> bool {
        false
    }

    fn save_config(&self, _config: &agnoperiph::game_profiles::AppConfig) -> Result<(), String> {
        Ok(())
    }

    fn send_notification(&self, title: &str, body: &str) -> Result<(), String> {
        self.notifications
            .lock()
            .unwrap()
            .push((title.to_owned(), body.to_owned()));
        Ok(())
    }

    fn open_url(&self, url: &str) -> Result<(), String> {
        self.opened.lock().unwrap().push(url.to_owned());
        Ok(())
    }

    fn launch_installer(&self, path: &std::path::Path) -> Result<bool, String> {
        self.launched.lock().unwrap().push(path.to_path_buf());
        Ok(false)
    }
}

/// A release source that never touches the network.
struct FixedReleases {
    release: Option<agnoperiph::updates::UpdateInfo>,
    downloads: std::sync::Mutex<Vec<(String, std::path::PathBuf)>>,
    download_error: Option<String>,
    /// What a successful download writes to the destination.
    payload: Vec<u8>,
}

/// SHA-256 of `abc`, the payload [`FixedReleases`] downloads by default.
fn abc_sha256() -> [u8; 32] {
    agnoperiph::updates::parse_sha256_digest(
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    )
    .unwrap()
}

impl FixedReleases {
    fn new(release: Option<agnoperiph::updates::UpdateInfo>) -> Self {
        Self {
            release,
            downloads: std::sync::Mutex::new(Vec::new()),
            download_error: None,
            payload: b"abc".to_vec(),
        }
    }

    fn failing_download(
        release: Option<agnoperiph::updates::UpdateInfo>,
        err: impl Into<String>,
    ) -> Self {
        Self {
            release,
            downloads: std::sync::Mutex::new(Vec::new()),
            download_error: Some(err.into()),
            payload: Vec::new(),
        }
    }

    fn take_downloads(&self) -> Vec<(String, std::path::PathBuf)> {
        std::mem::take(&mut *self.downloads.lock().unwrap())
    }
}

impl agnoperiph::updates::ReleaseSource for FixedReleases {
    fn latest(&self) -> Result<Option<agnoperiph::updates::UpdateInfo>, String> {
        Ok(self.release.clone())
    }

    fn download_installer(&self, url: &str, destination: &std::path::Path) -> Result<(), String> {
        self.downloads
            .lock()
            .unwrap()
            .push((url.to_owned(), destination.to_path_buf()));
        if let Some(err) = &self.download_error {
            return Err(err.clone());
        }
        std::fs::create_dir_all(destination.parent().unwrap()).map_err(|err| err.to_string())?;
        std::fs::write(destination, &self.payload).map_err(|err| err.to_string())
    }
}

#[gpui_kit::test]
fn game_profile_switch_sends_batched_windows_notification(cx: &mut TestAppContext) {
    let system = Arc::new(RecordingSystem::new());
    let timing = TimingLog::in_memory();
    let options = AppOptions::default()
        .with_system(system.clone())
        .with_timing_log(timing.clone());
    let (handle, app) = open_app_with(cx, MockPeripheralService::new(), options);

    click(cx, handle, "nav-game-profiles");
    type_into(cx, handle, "manual-game-name", "VALORANT");
    type_into(cx, handle, "manual-game-exe", "VALORANT-Win64-Shipping.exe");
    click(cx, handle, "add-manual-game");

    // Assign both Lamzu mouse and ATK RS7 keyboard presets for VALORANT, and a default for mouse.
    click(cx, handle, format!("target-{}-1", mouse()));
    click(cx, handle, format!("target-{}-3", keyboard()));
    click(cx, handle, "game-profile-default");
    click(cx, handle, format!("target-{}-0", mouse()));

    // Opening VALORANT switches both devices and sends one batched notification.
    let running = HashSet::from(["valorant-win64-shipping.exe".to_owned()]);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    let sent = system.take();
    assert_eq!(sent.len(), 1, "expected 1 batched notification: {sent:?}");
    assert_eq!(sent[0].0, "VALORANT — Presets switched");
    assert!(sent[0].1.contains("Lamzu Atlantis"), "{}", sent[0].1);
    assert!(sent[0].1.contains("ATK RS7"), "{}", sent[0].1);

    // Polling again with the same running game does not repeat the notification.
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    assert_eq!(system.take(), Vec::<(String, String)>::new());

    // Closing VALORANT restores the mouse preset and sends one restore notification.
    app.update(cx, |app, cx| app.handle_running_exes(&HashSet::new(), cx));
    settle(cx, handle);
    let sent = system.take();
    assert_eq!(sent.len(), 1, "expected 1 restore notification: {sent:?}");
    assert_eq!(sent[0].0, "Desktop / Default — Presets restored");
    assert!(sent[0].1.contains("Lamzu Atlantis"), "{}", sent[0].1);

    // Disabling "Notify on switch" suppresses future notifications.
    click(cx, handle, "notify-on-switch");
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    assert_eq!(system.take(), Vec::<(String, String)>::new());

    // Each of the three game changes is timed once, with or without a notification.
    let lines: Vec<String> = timing
        .lines()
        .into_iter()
        .filter(|line| line.contains(" op=game_switch "))
        .collect();
    assert_eq!(lines.len(), 3, "{lines:?}");
    for (line, game) in lines.iter().zip(["VALORANT", "desktop", "VALORANT"]) {
        assert!(line.contains(" op=game_switch "), "{line}");
        assert!(line.contains(&format!(" game=\"{game}\" ")), "{line}");
        assert!(line.contains(" failed=0 deferred=0"), "{line}");
        assert!(!line.contains(" writes=0 "), "{line}");
    }
}

#[gpui_kit::test]
fn auto_update_check_offers_download_and_dismiss(cx: &mut TestAppContext) {
    let system = Arc::new(RecordingSystem::new());
    let release_url = "https://github.com/D9theCoder/AgnoPeriph/releases/tag/v9.9.9";
    let releases = Arc::new(FixedReleases::new(Some(
        agnoperiph::updates::UpdateInfo::new("9.9.9", release_url),
    )));
    let options = AppOptions::default()
        .with_system(system.clone())
        .with_update_check(true)
        .with_release_source(releases);
    let (handle, app) = open_app_with(cx, MockPeripheralService::new(), options);
    settle(cx, handle);

    cx.update(|cx| {
        let update = app
            .read(cx)
            .update_available()
            .expect("the startup check must offer 9.9.9");
        assert_eq!(update.version(), "9.9.9");
    });

    click(cx, handle, "update-download");
    assert_eq!(system.take_opened(), [release_url.to_owned()]);
    assert_eq!(system.take_launched(), Vec::<std::path::PathBuf>::new());

    click(cx, handle, "update-dismiss");
    assert!(cx.update(|cx| app.read(cx).update_available().is_none()));
}

#[gpui_kit::test]
fn auto_update_downloads_and_launches_installer_when_asset_exists(cx: &mut TestAppContext) {
    let system = Arc::new(RecordingSystem::new());
    let release_url = "https://github.com/D9theCoder/AgnoPeriph/releases/tag/v9.9.9";
    let installer_url = "https://github.com/D9theCoder/AgnoPeriph/releases/download/v9.9.9/AgnoPeriph-Setup-x64.exe";
    let releases = Arc::new(FixedReleases::new(Some(
        agnoperiph::updates::UpdateInfo::new("9.9.9", release_url).with_installer(
            "AgnoPeriph-Setup-x64.exe",
            installer_url,
            abc_sha256(),
        ),
    )));
    let options = AppOptions::default()
        .with_system(system.clone())
        .with_update_check(true)
        .with_release_source(releases.clone());
    let (handle, app) = open_app_with(cx, MockPeripheralService::new(), options);
    settle(cx, handle);

    click(cx, handle, "update-download");
    settle(cx, handle);

    assert_eq!(system.take_opened(), Vec::<String>::new());
    let downloads = releases.take_downloads();
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].0, installer_url);
    assert_eq!(system.take_launched(), [downloads[0].1.clone()]);
    cx.update(|cx| {
        let app = app.read(cx);
        assert!(!app.is_installing_update());
        assert_eq!(app.banner(), None);
    });
    let _ = std::fs::remove_file(&downloads[0].1);
}

#[gpui_kit::test]
fn tampered_update_download_is_deleted_and_offers_the_release_page(cx: &mut TestAppContext) {
    let system = Arc::new(RecordingSystem::new());
    let release_url = "https://github.com/D9theCoder/AgnoPeriph/releases/tag/v9.9.8";
    let mut releases = FixedReleases::new(Some(
        agnoperiph::updates::UpdateInfo::new("9.9.8", release_url).with_installer(
            "AgnoPeriph-Setup-x64.exe",
            "https://github.com/D9theCoder/AgnoPeriph/releases/download/v9.9.8/AgnoPeriph-Setup-x64.exe",
            abc_sha256(),
        ),
    ));
    releases.payload = b"ab".to_vec();
    let releases = Arc::new(releases);
    let options = AppOptions::default()
        .with_system(system.clone())
        .with_update_check(true)
        .with_release_source(releases.clone());
    let (handle, app) = open_app_with(cx, MockPeripheralService::new(), options);
    settle(cx, handle);

    click(cx, handle, "update-download");
    settle(cx, handle);

    let downloads = releases.take_downloads();
    assert_eq!(downloads.len(), 1);
    assert!(
        !downloads[0].1.exists(),
        "the rejected installer is deleted"
    );
    assert_eq!(system.take_launched(), Vec::<std::path::PathBuf>::new());
    cx.update(|cx| {
        let app = app.read(cx);
        assert!(!app.is_installing_update());
        let banner = app
            .banner()
            .expect("a rejected installer must show a banner");
        assert!(banner.message().contains("checksum"));
        let update = app.update_available().expect("the update stays on offer");
        assert!(!update.has_installer());
    });

    click(cx, handle, "update-download");
    assert_eq!(system.take_opened(), [release_url.to_owned()]);
    assert_eq!(
        releases.take_downloads(),
        Vec::<(String, std::path::PathBuf)>::new()
    );
}

#[gpui_kit::test]
fn failed_update_download_shows_error_banner_without_launching(cx: &mut TestAppContext) {
    let system = Arc::new(RecordingSystem::new());
    let releases = Arc::new(FixedReleases::failing_download(
        Some(
            agnoperiph::updates::UpdateInfo::new(
                "9.9.9",
                "https://github.com/D9theCoder/AgnoPeriph/releases/tag/v9.9.9",
            )
            .with_installer(
                "AgnoPeriph-Setup-x64.exe",
                "https://github.com/D9theCoder/AgnoPeriph/releases/download/v9.9.9/AgnoPeriph-Setup-x64.exe",
                abc_sha256(),
            ),
        ),
        "network timeout",
    ));
    let options = AppOptions::default()
        .with_system(system.clone())
        .with_update_check(true)
        .with_release_source(releases);
    let (handle, app) = open_app_with(cx, MockPeripheralService::new(), options);
    settle(cx, handle);

    click(cx, handle, "update-download");
    settle(cx, handle);

    assert_eq!(system.take_opened(), Vec::<String>::new());
    assert_eq!(system.take_launched(), Vec::<std::path::PathBuf>::new());
    cx.update(|cx| {
        let app = app.read(cx);
        assert!(!app.is_installing_update());
        let banner = app
            .banner()
            .expect("failed update download must show a banner");
        assert!(banner.message().contains("network timeout"));
    });
    assert!(exists(cx, handle, "dismiss-banner"));
}

#[gpui_kit::test]
fn manual_update_check_stays_quiet_when_the_build_is_current(cx: &mut TestAppContext) {
    let system = Arc::new(RecordingSystem::new());
    let releases = Arc::new(FixedReleases::new(None));
    let options = AppOptions::default()
        .with_system(system.clone())
        .with_release_source(releases);
    let (handle, app) = open_app_with(cx, MockPeripheralService::new(), options);

    click(cx, handle, "nav-settings");
    click(cx, handle, "check-updates");
    cx.update(|cx| {
        let app = app.read(cx);
        assert!(!app.is_checking_updates());
        assert!(app.update_available().is_none());
    });
    assert_eq!(system.take_opened(), Vec::<String>::new());
}

fn device_snapshot(
    cx: &mut TestAppContext,
    app: &Entity<AgnoPeriphApp>,
    id: &DeviceId,
) -> DeviceSnapshot {
    cx.update(|cx| app.read(cx).device(id).unwrap().clone())
}

fn is_checked(cx: &mut TestAppContext, handle: AnyWindowHandle, id: &'static str) -> Option<bool> {
    cx.update_window(handle, |_, window, _| window.find(id).checked())
        .unwrap()
}

#[gpui_kit::test]
fn sensor_switches_follow_pointer_capabilities(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::multi_brand());
    let pulsar = DeviceId::new(MOCK_PULSAR_ID);
    click(cx, handle, device_element_id(&pulsar));

    assert_eq!(is_checked(cx, handle, "motion-sync"), Some(true));
    assert_eq!(is_checked(cx, handle, "angle-snapping"), Some(false));
    assert_eq!(is_checked(cx, handle, "ripple-control"), Some(true));

    click(cx, handle, "angle-snapping");
    click(cx, handle, "ripple-control");
    apply(cx, handle);
    let pointer = device_snapshot(cx, &app, &pulsar).pointer.unwrap();
    assert_eq!(pointer.snapshot.angle_snapping, Some(true));
    assert_eq!(pointer.snapshot.ripple_control, Some(false));
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.banner(), None);
        assert_eq!(
            app.packets().last().unwrap().outcome,
            PacketOutcome::DryRunSuppressed
        );
    });

    // Medium lift-off is offered between Low and High and applies like the others.
    assert!(exists(cx, handle, ("lod", 1u64)));
    assert!(exists(cx, handle, ("lod", 3u64)));
    assert!(exists(cx, handle, ("lod", 2u64)));
    click(cx, handle, ("lod", 2u64));
    click(cx, handle, ("lod", 3u64));
    let pointer = device_snapshot(cx, &app, &pulsar).pointer.unwrap();
    assert_eq!(pointer.snapshot.lod, Some(LiftOffDistance::Medium));

    // A mouse without these features shows none of their switches.
    click(cx, handle, device_element_id(&DeviceId::new(MOCK_RAZER_ID)));
    assert!(!exists(cx, handle, "motion-sync"));
    assert!(!exists(cx, handle, "angle-snapping"));
    assert!(!exists(cx, handle, "ripple-control"));
}

#[gpui_kit::test]
fn mouse_with_rgb_has_lighting_on_its_own_tab(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::multi_brand());
    let razer = DeviceId::new(MOCK_RAZER_ID);
    click(cx, handle, device_element_id(&razer));

    assert!(exists(cx, handle, ("polling-rate", 1000u64)));
    assert!(!exists(cx, handle, ("keymap-key", 0u64)));
    assert!(!exists(cx, handle, ("rgb-zone", 0u64)));
    open_tab(cx, handle, &app, KeyboardTab::Lighting);
    // Zone ids are the device's LED ids (0, 1, 4), not list positions.
    for zone in [0u64, 1, 4] {
        assert!(exists(cx, handle, ("rgb-zone", zone)), "zone {zone}");
    }
    // The drawing's parts pick their zones too, without touching the mouse.
    let packets = cx.update(|cx| app.read(cx).packets().len());
    click(cx, handle, "mouse-wheel");
    assert!(exists(cx, handle, "rgb-1-effect-Static"));
    click(cx, handle, "mouse-logo");
    assert!(exists(cx, handle, "rgb-4-effect-Static"));
    click(cx, handle, "mouse-art");
    assert!(exists(cx, handle, "rgb-0-effect-Static"));
    cx.update(|cx| {
        assert!(!app.read(cx).is_dirty());
        assert_eq!(app.read(cx).packets().len(), packets);
    });
    click(cx, handle, ("rgb-zone", 4u64));
    click(cx, handle, "rgb-4-effect-Static");
    apply(cx, handle);
    let rgb = device_snapshot(cx, &app, &razer).rgb.unwrap();
    let logo = rgb
        .snapshot
        .zones
        .iter()
        .find(|z| z.zone.value() == 4)
        .unwrap();
    assert!(matches!(logo.effect, RgbEffect::Static { .. }));
    cx.update(|cx| assert_eq!(app.read(cx).banner(), None));
}

#[gpui_kit::test]
fn a_tab_another_device_lacks_resolves_to_its_first(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    open_tab(cx, handle, &app, KeyboardTab::Sensor);
    click(cx, handle, device_element_id(&keyboard()));
    // The keyboard has no Sensor tab, so its first one is on screen and reported as current.
    cx.update(|cx| assert_eq!(app.read(cx).keyboard_tab(), KeyboardTab::Triggers));
    assert!(exists(cx, handle, ElementId::from(key_id(KEY_W))));
}

#[gpui_kit::test]
fn a_disabled_dpi_stepper_does_not_pick_its_stage(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    let pointer = |cx: &mut TestAppContext| device_snapshot(cx, &app, &mouse()).pointer.unwrap();
    let lowest = pointer(cx).capabilities.dpi_min;
    // Walk the first stage down to the sensor's minimum, then make another one active.
    for _ in 0..64 {
        click(cx, handle, ("dpi-dec", 0u64));
    }
    apply(cx, handle);
    assert_eq!(pointer(cx).snapshot.dpi_stages[0].x.value(), lowest);
    click(cx, handle, ("dpi-stage", 1u64));
    let before = pointer(cx).snapshot.active_dpi_stage;
    let packets = cx.update(|cx| app.read(cx).packets().len());

    click(cx, handle, ("dpi-dec", 0u64));

    assert_eq!(pointer(cx).snapshot.active_dpi_stage, before);
    assert_eq!(cx.update(|cx| app.read(cx).packets().len()), packets);
    assert!(!is_dirty(cx, &app));
}

#[gpui_kit::test]
fn dpi_stage_tiles_switch_stages_but_their_steppers_do_not(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    let active = |cx: &mut TestAppContext| {
        let pointer = device_snapshot(cx, &app, &mouse()).pointer.unwrap();
        pointer.snapshot.active_dpi_stage
    };
    assert_eq!(active(cx), 1);
    let packets = |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).packets().len());
    let before = packets(cx);

    // Stepping an inactive stage only stages its value; nothing reaches the mouse.
    click(cx, handle, ("dpi-inc", 2u64));
    click(cx, handle, ("dpi-dec", 3u64));
    assert_eq!(active(cx), 1);
    assert_eq!(pending_ids(cx, &app), [ChangeId::DpiStages]);
    assert_eq!(packets(cx), before);

    // Selecting a stage is immediate, from its name or anywhere else on its tile.
    click(cx, handle, ("dpi-active", 2u64));
    assert_eq!(active(cx), 2);
    click(cx, handle, ("dpi-stage", 0u64));
    assert_eq!(active(cx), 0);
}

#[gpui_kit::test]
fn via_keyboard_without_hall_effect_lands_on_its_own_tabs(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::multi_brand());
    let via = DeviceId::new(MOCK_VIA_ID);
    click(cx, handle, device_element_id(&via));

    // No Triggers tab, so the first available tab (Keybinds) is shown.
    assert!(exists(cx, handle, ("keymap-key", 17u64)));
    assert!(!exists(cx, handle, "open-calibration"));
    assert!(!exists(cx, handle, ("polling-rate", 1000u64)));

    // Key 17 is row 1, column 1 on the 16-column VIA matrix.
    click(cx, handle, ("keymap-key", 17u64));
    click(cx, handle, ("hid-key", 0x04u64));
    let keymap = device_snapshot(cx, &app, &via).keymap.unwrap();
    assert_eq!(keymap.snapshot.layers[0][17], KeyCode::standard(0x04));
    cx.update(|cx| assert_eq!(app.read(cx).banner(), None));

    // The tab bar lists only Keybinds, Lighting and Macros, in that order.
    let click_tab = |cx: &mut TestAppContext, index: usize| {
        cx.update_window(handle, |_, window, cx| {
            window.within("keyboard-tabs").click(index, cx);
        })
        .unwrap();
        settle(cx, handle);
    };
    click_tab(cx, 2);
    cx.update(|cx| assert_eq!(app.read(cx).keyboard_tab(), KeyboardTab::Macros));
    assert!(exists(cx, handle, "save-macros"));
    click_tab(cx, 1);
    cx.update(|cx| assert_eq!(app.read(cx).keyboard_tab(), KeyboardTab::Lighting));
    assert!(exists(cx, handle, "rgb-0-preset-13"));
    click(cx, handle, "rgb-0-preset-1");
    apply(cx, handle);
    let rgb = device_snapshot(cx, &app, &via).rgb.unwrap();
    assert!(matches!(
        rgb.snapshot.zones[0].effect,
        RgbEffect::Preset { id: 1, .. }
    ));
}

#[gpui_kit::test]
fn readonly_hall_effect_keyboard_reports_unsupported_writes(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::multi_brand());
    let wooting = DeviceId::new(MOCK_WOOTING_ID);
    click(cx, handle, device_element_id(&wooting));

    // 6 x 14 matrix: index 14 starts the second row, and every key is drawn.
    assert!(exists(cx, handle, key_id(14)));
    assert!(exists(cx, handle, key_id(83)));
    assert!(!exists(cx, handle, key_id(84)));
    assert!(!exists(cx, handle, "open-calibration"));

    click(cx, handle, key_id(14));
    click(cx, handle, "actuation-inc");
    apply(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        let banner = app.banner().expect("unsupported write shows a banner");
        assert!(banner.message().contains("Nothing was written"));
        assert!(banner.message().contains("unsupported capability"));
        let he = app.device(&wooting).unwrap().hall_effect.as_ref().unwrap();
        assert_eq!(he.key(KeyIndex::new(14)).unwrap().actuation, travel(200));
    });
}

fn pending_ids(cx: &mut TestAppContext, app: &Entity<AgnoPeriphApp>) -> Vec<ChangeId> {
    cx.update(|cx| {
        app.read(cx)
            .pending_changes()
            .into_iter()
            .map(|change| change.id)
            .collect()
    })
}

fn is_dirty(cx: &mut TestAppContext, app: &Entity<AgnoPeriphApp>) -> bool {
    cx.update(|cx| app.read(cx).is_dirty())
}

fn selected_id(cx: &mut TestAppContext, app: &Entity<AgnoPeriphApp>) -> Option<DeviceId> {
    cx.update(|cx| app.read(cx).selected_device_id().cloned())
}

#[gpui_kit::test]
fn dirty_bar_collects_edits_across_sections_and_applies_once(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    assert!(!exists(cx, handle, "dirty-apply"));

    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");
    click(cx, handle, "deadzone-top-inc");
    open_tab(cx, handle, &app, KeyboardTab::Lighting);
    click(cx, handle, "rgb-0-preset-5");
    open_tab(cx, handle, &app, KeyboardTab::Advanced);
    click(cx, handle, "config-win-lock");

    assert_eq!(
        pending_ids(cx, &app),
        [
            ChangeId::Actuation,
            ChangeId::Deadzones,
            ChangeId::Lighting(0),
            ChangeId::KeyboardConfig
        ]
    );
    // Nothing reached the keyboard yet.
    assert_eq!(key_actuation(cx, &app, KEY_E), 120);
    let snapshot = keyboard_snapshot(cx, &app);
    assert!(!snapshot.keyboard_config.as_ref().unwrap().snapshot.win_lock);

    cx.simulate_keystrokes(handle, "ctrl-s");
    settle(cx, handle);
    assert!(!is_dirty(cx, &app));
    assert!(!exists(cx, handle, "dirty-apply"));
    let snapshot = keyboard_snapshot(cx, &app);
    assert_eq!(key_actuation(cx, &app, KEY_E), 122);
    assert!(snapshot.keyboard_config.as_ref().unwrap().snapshot.win_lock);
    assert!(matches!(
        zone_effect(&snapshot, 0),
        RgbEffect::Preset { id: 5, .. }
    ));
}

#[gpui_kit::test]
fn undo_steps_back_one_edit_and_reverts_single_changes(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, ("dpi-inc", 1u64));
    click(cx, handle, ("polling-rate", 500u64));
    click(cx, handle, "angle-snapping");
    assert_eq!(pending_ids(cx, &app).len(), 3);

    cx.simulate_keystrokes(handle, "ctrl-z");
    settle(cx, handle);
    assert_eq!(
        pending_ids(cx, &app),
        [ChangeId::DpiStages, ChangeId::PollingRate]
    );
    click(cx, handle, "dirty-undo");
    assert_eq!(pending_ids(cx, &app), [ChangeId::DpiStages]);

    // The changes list reverts one entry without touching the rest.
    click(cx, handle, ("polling-rate", 250u64));
    click(cx, handle, "dirty-changes");
    assert!(cx.update(|cx| app.read(cx).is_changes_open()));
    click(cx, handle, "revert-dpi-stages");
    assert_eq!(pending_ids(cx, &app), [ChangeId::PollingRate]);
}

#[gpui_kit::test]
fn discard_clears_everything_and_offers_undo(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, ("dpi-inc", 1u64));
    click(cx, handle, ("polling-rate", 500u64));

    click(cx, handle, "dirty-discard");
    assert!(!is_dirty(cx, &app));
    // Let the notification slide in before clicking its action.
    cx.executor().advance_clock(Duration::from_millis(500));
    settle(cx, handle);
    assert!(exists(cx, handle, "discard-undo"));

    click(cx, handle, "discard-undo");
    cx.executor().advance_clock(Duration::from_millis(500));
    settle(cx, handle);
    assert_eq!(
        pending_ids(cx, &app),
        [ChangeId::DpiStages, ChangeId::PollingRate]
    );
    assert!(!exists(cx, handle, "discard-undo"));
}

fn active_slot(
    cx: &mut TestAppContext,
    app: &Entity<AgnoPeriphApp>,
    device: &DeviceId,
) -> Option<u8> {
    cx.update(|cx| {
        app.read(cx)
            .tray_model()
            .devices
            .iter()
            .find(|d| d.id == *device)
            .and_then(|d| d.active_slot)
    })
}

fn request_switch(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    app: &Entity<AgnoPeriphApp>,
    device: &DeviceId,
    slot: u8,
) {
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.request_profile_switch(device, slot, window, cx);
        });
    })
    .unwrap();
    settle(cx, handle);
}

#[gpui_kit::test]
fn switching_preset_with_unsaved_edits_asks_first(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    let mouse = DeviceId::new(MOCK_MOUSE_ID);
    click(cx, handle, ("dpi-inc", 1u64));
    assert_eq!(active_slot(cx, &app, &mouse), Some(0));

    request_switch(cx, handle, &app, &mouse, 1);
    assert!(exists(cx, handle, "guard-cancel"));
    click(cx, handle, "guard-cancel");
    assert_eq!(active_slot(cx, &app, &mouse), Some(0));
    assert!(is_dirty(cx, &app));

    request_switch(cx, handle, &app, &mouse, 1);
    click(cx, handle, "guard-discard");
    assert_eq!(active_slot(cx, &app, &mouse), Some(1));
    assert!(!is_dirty(cx, &app));
}

fn has_retry(cx: &mut TestAppContext, handle: AnyWindowHandle) -> bool {
    use gpui_kit::test::TestQueryExt as _;
    cx.update_window(handle, |_, window, _| {
        window.try_find_by_label("Retry").is_some()
    })
    .unwrap()
}

fn has_unsaved(cx: &mut TestAppContext, app: &Entity<AgnoPeriphApp>, device: &DeviceId) -> bool {
    cx.update(|cx| app.read(cx).has_unsaved(device))
}

#[gpui_kit::test]
fn each_device_keeps_its_own_unsaved_edits(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");

    // Switching away asks nothing, and the other device starts clean.
    click(cx, handle, device_element_id(&mouse()));
    assert!(!exists(cx, handle, "guard-cancel"));
    assert_eq!(selected_id(cx, &app), Some(mouse()));
    assert!(!is_dirty(cx, &app));
    assert!(has_unsaved(cx, &app, &keyboard()));

    // Coming back brings the edit and its undo step with it.
    click(cx, handle, ("dpi-inc", 1u64));
    click(cx, handle, device_element_id(&keyboard()));
    assert_eq!(pending_ids(cx, &app), [ChangeId::Actuation]);
    assert!(has_unsaved(cx, &app, &mouse()));
    let shown = cx.update(|cx| {
        let device = app.read(cx).selected_device().unwrap();
        let he = device.hall_effect.as_ref().unwrap();
        he.snapshot.keys.clone()
    });
    let e = shown.iter().find(|k| k.key.value() == KEY_E).unwrap();
    assert_eq!(e.actuation.as_hundredths(), 122);
    click(cx, handle, "dirty-undo");
    assert!(!is_dirty(cx, &app));
    assert!(!has_unsaved(cx, &app, &keyboard()));

    // Apply writes only the device on screen.
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");
    apply(cx, handle);
    assert_eq!(key_actuation(cx, &app, KEY_E), 122);
    assert!(has_unsaved(cx, &app, &mouse()));
    let pointer = device_snapshot(cx, &app, &mouse()).pointer.unwrap();
    assert_eq!(pointer.snapshot.dpi_stages[1].x.value(), 800);

    // A preset switch for a device with parked edits shows that device and asks first.
    request_switch(cx, handle, &app, &mouse(), 1);
    assert_eq!(selected_id(cx, &app), Some(mouse()));
    assert!(exists(cx, handle, "guard-cancel"));
    click(cx, handle, "guard-cancel");
    assert_eq!(pending_ids(cx, &app), [ChangeId::DpiStages]);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(0));
}

#[gpui_kit::test]
fn a_write_finishing_after_a_device_switch_clears_only_its_own_edits(cx: &mut TestAppContext) {
    let service = Arc::new(ScriptedService::new());
    *service.fail_polling_rate.lock().unwrap() = true;
    let (handle, app) = open_app(cx, SharedService(service.clone()));
    click(cx, handle, ("dpi-inc", 1u64));
    click(cx, handle, ("polling-rate", 500u64));
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");
    click(cx, handle, device_element_id(&mouse()));

    // The mouse's write is still in flight when the keyboard takes the screen.
    let apply_then_leave = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.apply_draft(window, cx);
                app.select_device(keyboard(), cx);
            });
        })
        .unwrap();
        settle(cx, handle);
    };
    apply_then_leave(cx);

    assert_eq!(pending_ids(cx, &app), [ChangeId::Actuation]);
    assert!(!has_retry(cx, handle));
    assert!(has_unsaved(cx, &app, &mouse()));

    click(cx, handle, device_element_id(&mouse()));
    assert_eq!(pending_ids(cx, &app), [ChangeId::PollingRate]);
    assert!(has_retry(cx, handle));

    *service.fail_polling_rate.lock().unwrap() = false;
    apply_then_leave(cx);
    assert!(!has_unsaved(cx, &app, &mouse()));
    assert_eq!(pending_ids(cx, &app), [ChangeId::Actuation]);
}

#[gpui_kit::test]
fn a_disconnected_device_takes_its_parked_edits_with_it(cx: &mut TestAppContext) {
    let service = Arc::new(ScriptedService::new());
    let (handle, app) = open_app(cx, SharedService(service.clone()));
    click(cx, handle, ("dpi-inc", 1u64));
    click(cx, handle, device_element_id(&keyboard()));

    click(cx, handle, "refresh");
    assert!(has_unsaved(cx, &app, &mouse()));

    *service.hide_mouse.lock().unwrap() = true;
    click(cx, handle, "refresh");
    assert!(!has_unsaved(cx, &app, &mouse()));

    *service.hide_mouse.lock().unwrap() = false;
    click(cx, handle, "refresh");
    click(cx, handle, device_element_id(&mouse()));
    assert!(!is_dirty(cx, &app));
}

#[gpui_kit::test]
fn auto_switch_leaves_a_device_with_parked_edits_alone(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    let id = cx.update(|cx| {
        app.update(cx, |app, cx| {
            let id = app.add_game_profile("Valorant", "VALORANT-Win64-Shipping.exe", "", cx);
            app.set_game_target(Some(&id), &keyboard(), Some(1), cx);
            app.set_game_target(Some(&id), &mouse(), Some(1), cx);
            id
        })
    });
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");
    click(cx, handle, device_element_id(&mouse()));

    let running = HashSet::from(["valorant-win64-shipping.exe".to_owned()]);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);

    assert_eq!(
        cx.update(|cx| app.read(cx).active_game().map(str::to_owned)),
        Some(id)
    );
    assert_eq!(active_slot(cx, &app, &mouse()), Some(1));
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(0));
    assert!(has_unsaved(cx, &app, &keyboard()));
    let status = |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).auto_switch_status());
    assert_eq!(
        status(cx),
        "Detected Valorant. ATK RS7 RGB switches once its changes are applied or discarded."
    );

    // Once the edit is gone, the next process poll switches it.
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, "dirty-discard");
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(1));
    assert_eq!(status(cx), "Detected Valorant. Its presets are active.");
}

#[gpui_kit::test]
fn quick_presets_stage_without_writing(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    let packets = cx.update(|cx| app.read(cx).packets().len());
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.load_quick_preset(QuickPreset::FpsLowActuation, cx);
        });
    });
    settle(cx, handle);
    assert!(pending_ids(cx, &app).contains(&ChangeId::Actuation));
    assert_eq!(key_actuation(cx, &app, KEY_E), 120);
    assert_eq!(cx.update(|cx| app.read(cx).packets().len()), packets);

    apply(cx, handle);
    assert!(key_actuation(cx, &app, KEY_E) < 120);
}

#[gpui_kit::test]
fn profile_json_round_trips_through_the_import_preview(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");
    apply(cx, handle);
    let (file_name, json) = cx
        .update(|cx| app.read(cx).export_profile_json())
        .expect("keyboard exports");
    assert!(
        std::path::Path::new(&file_name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    );

    // Restore the default actuation, then import the exported file.
    click(cx, handle, "restore-default-keys");
    apply(cx, handle);
    assert_eq!(key_actuation(cx, &app, KEY_E), 120);
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.open_import_preview(&file_name, &json, window, cx);
        });
    })
    .unwrap();
    settle(cx, handle);
    assert!(exists(cx, handle, "import-confirm"));
    click(cx, handle, "import-confirm");
    assert!(pending_ids(cx, &app).contains(&ChangeId::Actuation));
    assert_eq!(key_actuation(cx, &app, KEY_E), 120, "imports stage first");
    apply(cx, handle);
    assert_eq!(key_actuation(cx, &app, KEY_E), 122);

    // A broken file shows the error and offers another file, not Import.
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.open_import_preview("notes.json", "{ not json", window, cx);
        });
    })
    .unwrap();
    settle(cx, handle);
    assert!(!exists(cx, handle, "import-confirm"));
    assert!(exists(cx, handle, "import-choose-another"));
}

#[gpui_kit::test]
fn export_asks_for_a_path_and_writes_the_file(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    let target =
        std::env::temp_dir().join(format!("agnoperiph-export-{}.json", std::process::id()));
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| app.begin_export(window, cx));
    })
    .unwrap();
    assert!(cx.did_prompt_for_new_path());
    let chosen = target.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    // The write runs on the background executor; give it a few turns.
    for _ in 0..50 {
        settle(cx, handle);
        if target.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let text = std::fs::read_to_string(&target).expect("export written");
    let _ = std::fs::remove_file(&target);
    let (_, expected) = cx.update(|cx| app.read(cx).export_profile_json()).unwrap();
    assert_eq!(text, expected);
}

#[gpui_kit::test]
fn live_key_tester_polls_only_while_visible(cx: &mut TestAppContext) {
    let service = MockPeripheralService::new();
    service.set_live_key_travel(
        &keyboard(),
        vec![KeyTravelSample::new(KeyIndex::new(KEY_E), travel(180))],
    );
    let (handle, app) = open_app(cx, service);
    click(cx, handle, device_element_id(&keyboard()));
    let polls = |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).live_travel_polls());
    let polling = |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).is_live_polling());
    assert!(cx.update(|cx| app.read(cx).has_live_travel()));

    for _ in 0..3 {
        cx.executor().advance_clock(LIVE_POLL_INTERVAL);
        settle(cx, handle);
    }
    assert!(polls(cx) >= 2);
    cx.update(|cx| {
        let app = app.read(cx);
        assert!(app.is_live_polling());
        assert_eq!(app.tester_key(), KeyIndex::new(KEY_E));
        assert_eq!(app.tester_depth(), 180);
    });

    // Another tab stops polling.
    open_tab(cx, handle, &app, KeyboardTab::Lighting);
    let stopped = polls(cx);
    cx.executor().advance_clock(LIVE_POLL_INTERVAL * 4);
    settle(cx, handle);
    assert!(!polling(cx));
    assert_eq!(polls(cx), stopped);

    // Back on Triggers it resumes.
    open_tab(cx, handle, &app, KeyboardTab::Triggers);
    assert!(polling(cx));

    // Leaving the device stops it too.
    click(cx, handle, device_element_id(&DeviceId::new(MOCK_MOUSE_ID)));
    assert!(!polling(cx));

    // So do the other screens, and coming back to the keyboard resumes it each time.
    for screen in ["nav-game-profiles", "nav-settings"] {
        click(cx, handle, device_element_id(&keyboard()));
        assert!(polling(cx), "polling again before opening {screen}");
        click(cx, handle, screen);
        assert!(!polling(cx), "{screen} must stop polling");
    }
    click(cx, handle, device_element_id(&keyboard()));
    assert!(polling(cx));

    // Closing to the tray stops it until a window is attached again.
    app.update(cx, AgnoPeriphApp::detach_window);
    assert!(!polling(cx));
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| app.attach_window(window, cx));
    })
    .unwrap();
    settle(cx, handle);
    assert!(polling(cx));
}

#[gpui_kit::test]
fn live_key_tester_pauses_while_minimized_but_not_while_unfocused(cx: &mut TestAppContext) {
    let service = MockPeripheralService::new();
    service.set_live_key_travel(
        &keyboard(),
        vec![KeyTravelSample::new(KeyIndex::new(KEY_E), travel(180))],
    );
    let (handle, app) = open_app(cx, service);
    click(cx, handle, device_element_id(&keyboard()));
    let polls = |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).live_travel_polls());
    let polling = |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).is_live_polling());
    let wait = |cx: &mut TestAppContext| {
        for _ in 0..4 {
            cx.executor().advance_clock(LIVE_POLL_INTERVAL);
            settle(cx, handle);
        }
    };

    // Unfocused but on screen, as when watched from a second monitor: reads continue.
    cx.update_window(handle, |_, window, _| window.activate_window())
        .unwrap();
    settle(cx, handle);
    cx.update_window(handle, |_, window, _| assert!(window.is_window_active()))
        .unwrap();
    VisualTestContext::from_window(handle, cx).deactivate_window();
    settle(cx, handle);
    cx.update_window(handle, |_, window, _| assert!(!window.is_window_active()))
        .unwrap();
    let unfocused = polls(cx);
    wait(cx);
    assert!(polling(cx));
    assert!(polls(cx) > unfocused);

    // Minimized: no reads at all.
    cx.simulate_window_visibility_change(handle, WindowVisibility::Hidden);
    settle(cx, handle);
    assert!(!polling(cx));
    let minimized = polls(cx);
    wait(cx);
    assert_eq!(polls(cx), minimized);

    // Restoring resumes them.
    cx.simulate_window_visibility_change(handle, WindowVisibility::Visible);
    settle(cx, handle);
    assert!(polling(cx));
    wait(cx);
    assert!(polls(cx) > minimized);
}

#[gpui_kit::test]
fn live_key_tester_resumes_after_calibration(cx: &mut TestAppContext) {
    let service = MockPeripheralService::new();
    service.set_live_key_travel(
        &keyboard(),
        vec![KeyTravelSample::new(KeyIndex::new(KEY_E), travel(180))],
    );
    let (handle, app) = open_app(cx, service);
    click(cx, handle, device_element_id(&keyboard()));
    let polls = |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).live_travel_polls());
    let polling = |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).is_live_polling());
    let wait = |cx: &mut TestAppContext| {
        for _ in 0..4 {
            cx.executor().advance_clock(LIVE_POLL_INTERVAL);
            settle(cx, handle);
        }
    };

    click(cx, handle, "open-calibration");
    click(cx, handle, "calibration-start");
    wait(cx);
    assert!(!polling(cx), "calibration owns the keyboard");

    click(cx, handle, "calibration-finish");
    let finished = polls(cx);
    wait(cx);
    assert!(polling(cx));
    assert!(polls(cx) > finished);
}

#[gpui_kit::test]
fn live_key_tester_recovers_from_disconnect_without_refresh(cx: &mut TestAppContext) {
    let service = MockPeripheralService::new();
    service.set_live_key_travel(
        &keyboard(),
        vec![KeyTravelSample::new(KeyIndex::new(KEY_E), travel(210))],
    );
    service.fail_live_key_travel(
        &keyboard(),
        2,
        "HID I/O error: hidapi error: WriteFile: (0x0000048F) The device is not connected.",
    );

    let (handle, app) = open_app(cx, service);
    click(cx, handle, device_element_id(&keyboard()));

    // First poll hits the simulated 0x0000048F disconnect: polling must stay alive and show a
    // clean reconnecting note instead of permanently stopping.
    cx.executor().advance_clock(LIVE_POLL_INTERVAL);
    settle(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        assert!(app.is_live_polling(), "disconnect must not stop polling");
        assert_eq!(app.tester_error(), Some("Reconnecting to keyboard…"));
        assert_eq!(app.tester_depth(), 0);
    });

    // Second retry (after backoff) hits the second simulated failure, still stays alive.
    cx.executor().advance_clock(LIVE_RETRY_INTERVAL);
    settle(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        assert!(app.is_live_polling());
        assert_eq!(app.tester_error(), Some("Reconnecting to keyboard…"));
    });

    // Third retry (after 2x backoff) succeeds automatically without clicking Refresh.
    cx.executor().advance_clock(LIVE_RETRY_INTERVAL * 2);
    settle(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        assert!(app.is_live_polling());
        assert_eq!(app.tester_error(), None);
        assert_eq!(app.tester_key(), KeyIndex::new(KEY_E));
        assert_eq!(app.tester_depth(), 210);
    });
}

#[gpui_kit::test]
fn keyboard_shortcuts_drive_navigation(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());

    cx.simulate_keystrokes(handle, "ctrl-2");
    settle(cx, handle);
    assert_eq!(selected_id(cx, &app), Some(keyboard()));

    cx.simulate_keystrokes(handle, "ctrl-tab");
    settle(cx, handle);
    assert_eq!(
        cx.update(|cx| app.read(cx).keyboard_tab()),
        KeyboardTab::Keybinds
    );
    cx.simulate_keystrokes(handle, "ctrl-shift-tab ctrl-shift-tab");
    settle(cx, handle);
    assert_eq!(
        cx.update(|cx| app.read(cx).keyboard_tab()),
        KeyboardTab::Advanced
    );

    cx.simulate_keystrokes(handle, "ctrl-/");
    settle(cx, handle);
    assert!(cx.update(|cx| app.read(cx).is_shortcuts_open()));
    cx.simulate_keystrokes(handle, "escape");
    settle(cx, handle);
    assert!(!cx.update(|cx| app.read(cx).is_shortcuts_open()));
    click(cx, handle, "shortcuts-toggle");
    assert!(cx.update(|cx| app.read(cx).is_shortcuts_open()));

    cx.simulate_keystrokes(handle, "ctrl-1");
    settle(cx, handle);
    assert_eq!(selected_id(cx, &app), Some(DeviceId::new(MOCK_MOUSE_ID)));
}

#[gpui_kit::test]
fn vid_pid_shows_only_with_developer_tools(cx: &mut TestAppContext) {
    let (handle, _) = open_app(cx, MockPeripheralService::new());
    assert!(exists(cx, handle, "device-vid-pid"));
    let (handle, _) = open_app_with(
        cx,
        MockPeripheralService::new(),
        AppOptions::default().with_dev_tools(false),
    );
    assert!(!exists(cx, handle, "device-vid-pid"));
}

/// Mock keyboard that also advertises Fn inversion and game mode.
struct FunctionKeysService {
    inner: MockPeripheralService,
}

impl FunctionKeysService {
    fn advertise(mut device: DeviceSnapshot) -> DeviceSnapshot {
        if let Some(config) = device.keyboard_config.as_mut() {
            config.capabilities.supports_fn_inversion = true;
            config.capabilities.supports_game_mode = true;
        }
        device
    }
}

impl PeripheralService for FunctionKeysService {
    fn is_dry_run(&self) -> bool {
        self.inner.is_dry_run()
    }

    fn set_dry_run(&self, dry_run: bool) {
        self.inner.set_dry_run(dry_run);
    }

    fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>> {
        Ok(self
            .inner
            .refresh()?
            .into_iter()
            .map(Self::advertise)
            .collect())
    }

    fn apply(
        &self,
        device: &DeviceId,
        change: SettingChange,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.inner.apply(device, change).map(Self::advertise)
    }

    fn packet_log(&self) -> Vec<PacketTraceEntry> {
        self.inner.packet_log()
    }

    fn clear_packet_log(&self) {
        self.inner.clear_packet_log();
    }
}

#[gpui_kit::test]
fn function_key_toggles_follow_keyboard_capabilities(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    open_tab(cx, handle, &app, KeyboardTab::Advanced);
    assert!(!exists(cx, handle, "config-fn-inversion"));
    assert!(!exists(cx, handle, "config-game-mode"));

    let (handle, app) = open_app(
        cx,
        FunctionKeysService {
            inner: MockPeripheralService::new(),
        },
    );
    click(cx, handle, device_element_id(&keyboard()));
    open_tab(cx, handle, &app, KeyboardTab::Advanced);
    assert_eq!(is_checked(cx, handle, "config-fn-inversion"), Some(false));
    click(cx, handle, "config-fn-inversion");
    click(cx, handle, "config-game-mode");
    assert_eq!(pending_ids(cx, &app), [ChangeId::KeyboardConfig]);
    cx.update(|cx| {
        let app = app.read(cx);
        let shown = app
            .selected_device()
            .unwrap()
            .keyboard_config
            .as_ref()
            .unwrap();
        assert!(shown.snapshot.fn_inversion);
        assert!(shown.snapshot.game_mode);
    });
}

/// Mock devices with scripted differences: no paired keys, an unplugged mouse, a fixed
/// mouse battery level, or a polling-rate write that fails.
struct ScriptedService {
    inner: MockPeripheralService,
    strip_pairs: bool,
    hide_mouse: Mutex<bool>,
    mouse_battery: Mutex<Option<u8>>,
    fail_polling_rate: Mutex<bool>,
}

impl ScriptedService {
    fn new() -> Self {
        Self {
            inner: MockPeripheralService::new(),
            strip_pairs: false,
            hide_mouse: Mutex::new(false),
            mouse_battery: Mutex::new(None),
            fail_polling_rate: Mutex::new(false),
        }
    }

    fn adjust(&self, mut device: DeviceSnapshot) -> DeviceSnapshot {
        if self.strip_pairs
            && let Some(he) = device.hall_effect.as_mut()
        {
            he.snapshot.socd_pairs.clear();
            he.snapshot.rapid_switch_pairs.clear();
        }
        if let Some(pct) = *self.mouse_battery.lock().unwrap()
            && device.info.id == mouse()
        {
            device.battery = Some(BatteryStatus::new(
                Some(pct),
                None,
                ChargingState::Discharging,
                true,
            ));
        }
        device
    }
}

impl PeripheralService for ScriptedService {
    fn is_dry_run(&self) -> bool {
        self.inner.is_dry_run()
    }

    fn set_dry_run(&self, dry_run: bool) {
        self.inner.set_dry_run(dry_run);
    }

    fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>> {
        Ok(self
            .inner
            .refresh()?
            .into_iter()
            .filter(|d| !(*self.hide_mouse.lock().unwrap() && d.info.id == mouse()))
            .map(|d| self.adjust(d))
            .collect())
    }

    fn apply(
        &self,
        device: &DeviceId,
        change: SettingChange,
    ) -> Result<DeviceSnapshot, ApplyError> {
        if *self.fail_polling_rate.lock().unwrap()
            && matches!(
                change,
                SettingChange::Pointer(PointerChange::PollingRate(_))
            )
        {
            return Err(ApplyError::rejected(CoreError::NotConnected(
                "timed out waiting for the receiver".to_owned(),
            )));
        }
        self.inner.apply(device, change).map(|d| self.adjust(d))
    }

    fn packet_log(&self) -> Vec<PacketTraceEntry> {
        self.inner.packet_log()
    }

    fn clear_packet_log(&self) {
        self.inner.clear_packet_log();
    }
}

#[gpui_kit::test]
fn rewriting_every_key_asks_first_from_the_bar_and_the_guard(cx: &mut TestAppContext) {
    // Without paired keys, a quick preset covers every key, which the keyboard writes by
    // erasing and rewriting its whole onboard actuation table.
    let service = ScriptedService {
        strip_pairs: true,
        ..ScriptedService::new()
    };
    let (handle, app) = open_app(cx, service);
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, "dry-run");
    click(cx, handle, "ok");
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.load_quick_preset(QuickPreset::Typing, cx);
        });
    });
    settle(cx, handle);

    // Cancel keeps everything staged and writes nothing.
    apply(cx, handle);
    assert!(exists(cx, handle, "cancel"));
    click(cx, handle, "cancel");
    assert!(is_dirty(cx, &app));
    assert_eq!(key_actuation(cx, &app, KEY_E), 120);

    // "Apply and switch" asks too; cancelling it stays on the preset with the edit.
    click(cx, handle, ("preset", 1u64));
    click(cx, handle, "guard-apply");
    assert!(exists(cx, handle, "cancel"));
    click(cx, handle, "cancel");
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(0));
    assert!(is_dirty(cx, &app));

    // A later Apply from the bar doesn't run the abandoned switch.
    apply(cx, handle);
    click(cx, handle, "ok");
    assert!(!is_dirty(cx, &app));
    let preset_travel = key_actuation(cx, &app, KEY_E);
    assert_ne!(preset_travel, 120);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(0));

    // Confirmed through the guard, it writes and then switches.
    cx.update(|cx| {
        app.update(cx, |app, cx| {
            app.load_quick_preset(QuickPreset::FpsLowActuation, cx);
        });
    });
    settle(cx, handle);
    click(cx, handle, ("preset", 1u64));
    click(cx, handle, "guard-apply");
    assert!(exists(cx, handle, "ok"));
    click(cx, handle, "ok");
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(1));
    assert!(!is_dirty(cx, &app));
    request_switch(cx, handle, &app, &keyboard(), 0);
    assert_ne!(key_actuation(cx, &app, KEY_E), preset_travel);
}

#[gpui_kit::test]
fn tray_profile_switch_keeps_unsaved_edits_until_confirmed(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    let mouse = DeviceId::new(MOCK_MOUSE_ID);
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");
    click(cx, handle, "nav-game-profiles");

    // Another device switches at once and leaves the keyboard's edit alone.
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.request_tray_profile_switch(&mouse, 1, window, cx);
        });
    })
    .unwrap();
    settle(cx, handle);
    assert!(!exists(cx, handle, "guard-apply"));
    assert_eq!(active_slot(cx, &app, &mouse), Some(1));
    assert!(is_dirty(cx, &app));

    // The edited device asks first, back on its own page.
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.request_tray_profile_switch(&keyboard(), 1, window, cx);
        });
    })
    .unwrap();
    settle(cx, handle);
    assert!(exists(cx, handle, "guard-apply"));
    assert!(is_dirty(cx, &app));
    assert_eq!(cx.update(|cx| app.read(cx).route()), Route::Device);
    assert_eq!(selected_id(cx, &app), Some(keyboard()));
    click(cx, handle, "guard-cancel");
    assert!(is_dirty(cx, &app));
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(0));
}

#[gpui_kit::test]
fn partial_apply_keeps_only_the_failed_change_and_retries(cx: &mut TestAppContext) {
    let service = Arc::new(ScriptedService::new());
    *service.fail_polling_rate.lock().unwrap() = true;
    let (handle, app) = open_app(cx, SharedService(service.clone()));
    click(cx, handle, ("dpi-inc", 1u64));
    click(cx, handle, ("polling-rate", 500u64));
    apply(cx, handle);

    assert_eq!(pending_ids(cx, &app), [ChangeId::PollingRate]);
    assert!(has_retry(cx, handle));
    let pointer = device_snapshot(cx, &app, &mouse()).pointer.unwrap();
    assert_eq!(pointer.snapshot.dpi_stages[1].x.value(), 900);

    *service.fail_polling_rate.lock().unwrap() = false;
    apply(cx, handle);
    assert!(!is_dirty(cx, &app));
    assert!(!has_retry(cx, handle));
    let pointer = device_snapshot(cx, &app, &mouse()).pointer.unwrap();
    assert_eq!(
        pointer.snapshot.polling_rate,
        PollingRateHz::from_hz(500).unwrap()
    );
}

/// Lets a test keep a handle on the service it hands to the app.
struct SharedService(Arc<ScriptedService>);

impl PeripheralService for SharedService {
    fn is_dry_run(&self) -> bool {
        self.0.is_dry_run()
    }

    fn set_dry_run(&self, dry_run: bool) {
        self.0.set_dry_run(dry_run);
    }

    fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>> {
        self.0.refresh()
    }

    fn apply(
        &self,
        device: &DeviceId,
        change: SettingChange,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.0.apply(device, change)
    }

    fn packet_log(&self) -> Vec<PacketTraceEntry> {
        self.0.packet_log()
    }

    fn clear_packet_log(&self) {
        self.0.clear_packet_log();
    }
}

#[gpui_kit::test]
fn low_battery_alerts_fire_once_per_threshold_and_respect_the_switch(cx: &mut TestAppContext) {
    let service = Arc::new(ScriptedService::new());
    *service.mouse_battery.lock().unwrap() = Some(15);
    let system = Arc::new(RecordingSystem::new());
    let options = AppOptions::default().with_system(system.clone());
    let (handle, app) = open_app_with(cx, SharedService(service.clone()), options);

    let sent = system.take();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].0.contains("battery at 15%"), "{}", sent[0].0);

    // A second reading at the same level doesn't repeat it.
    click(cx, handle, "refresh");
    assert_eq!(system.take(), Vec::<(String, String)>::new());

    // With alerts off, even the 5% threshold stays quiet.
    click(cx, handle, "nav-settings");
    click(cx, handle, "pref-low-battery");
    assert!(!cx.update(|cx| app.read(cx).config().low_battery_alerts));
    *service.mouse_battery.lock().unwrap() = Some(4);
    click(cx, handle, "refresh");
    assert_eq!(system.take(), Vec::<(String, String)>::new());
}

#[gpui_kit::test]
fn shortcuts_still_work_after_overlays_close(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");

    // Escape on the guard keeps the edit.
    click(cx, handle, ("preset", 1u64));
    assert!(exists(cx, handle, "guard-apply"));
    cx.simulate_keystrokes(handle, "escape");
    settle(cx, handle);
    cx.executor().advance_clock(Duration::from_millis(500));
    settle(cx, handle);
    assert!(!exists(cx, handle, "guard-apply"));
    assert!(is_dirty(cx, &app));

    click(cx, handle, ("preset", 1u64));
    click(cx, handle, "guard-cancel");
    cx.simulate_keystrokes(handle, "ctrl-s");
    settle(cx, handle);
    assert!(!is_dirty(cx, &app));
    assert_eq!(key_actuation(cx, &app, KEY_E), 122);

    // After the discard toast's Undo, Ctrl+S still reaches the app.
    click(cx, handle, "actuation-inc");
    click(cx, handle, "dirty-discard");
    cx.executor().advance_clock(Duration::from_millis(500));
    settle(cx, handle);
    click(cx, handle, "discard-undo");
    cx.simulate_keystrokes(handle, "ctrl-s");
    settle(cx, handle);
    assert!(!is_dirty(cx, &app));
    assert_eq!(key_actuation(cx, &app, KEY_E), 124);
}

#[gpui_kit::test]
fn discard_undo_never_lands_on_another_device(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");
    click(cx, handle, "dirty-discard");
    cx.executor().advance_clock(Duration::from_millis(500));
    settle(cx, handle);
    click(cx, handle, device_element_id(&DeviceId::new(MOCK_MOUSE_ID)));
    if exists(cx, handle, "discard-undo") {
        click(cx, handle, "discard-undo");
    }
    assert!(!is_dirty(cx, &app));
    assert_eq!(pending_ids(cx, &app), []);
}

#[gpui_kit::test]
fn apply_and_switch_preset_writes_into_the_old_preset(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");
    request_switch(cx, handle, &app, &keyboard(), 1);
    click(cx, handle, "guard-apply");
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(1));
    assert!(!is_dirty(cx, &app));

    // Back on the first preset, the applied edit is still there.
    request_switch(cx, handle, &app, &keyboard(), 0);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(0));
    assert_eq!(key_actuation(cx, &app, KEY_E), 122);
}

#[gpui_kit::test]
fn import_reads_the_picked_file(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    let (_, json) = cx.update(|cx| app.read(cx).export_profile_json()).unwrap();
    let source =
        std::env::temp_dir().join(format!("agnoperiph-import-{}.json", std::process::id()));
    std::fs::write(&source, json).unwrap();

    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| app.begin_import(window, cx));
    })
    .unwrap();
    assert!(cx.did_prompt_for_paths());
    let picked = source.clone();
    cx.simulate_path_prompt_response(move |_| Some(vec![picked]));
    // The read runs on the background executor; give it a few turns.
    for _ in 0..50 {
        settle(cx, handle);
        if exists(cx, handle, "import-confirm") {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_file(&source);
    assert!(exists(cx, handle, "import-confirm"));
}

#[gpui_kit::test]
fn profile_tools_menus_open_from_the_preset_bar(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt as _;
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    let has_label = |cx: &mut TestAppContext, label: &'static str| {
        cx.update_window(handle, |_, window, _| {
            window.try_find_by_label(label).is_some()
        })
        .unwrap()
    };

    click(cx, handle, "quick-presets");
    assert!(has_label(cx, "Typing"));
    cx.simulate_keystrokes(handle, "escape");
    settle(cx, handle);

    click(cx, handle, "profile-file-menu");
    assert!(has_label(cx, "Export to JSON…"));
    assert!(!is_dirty(cx, &app));
}

#[gpui_kit::test]
fn auto_switch_retries_once_after_transient_game_exit_failure(cx: &mut TestAppContext) {
    use agnoperiph::game_profiles::{AppConfig, GameProfile};

    struct FlakyRevertService {
        inner: MockPeripheralService,
        fail_remaining: Arc<Mutex<usize>>,
    }

    impl PeripheralService for FlakyRevertService {
        fn is_dry_run(&self) -> bool {
            self.inner.is_dry_run()
        }

        fn set_dry_run(&self, dry_run: bool) {
            self.inner.set_dry_run(dry_run);
        }

        fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>> {
            self.inner.refresh()
        }

        fn apply(
            &self,
            device: &DeviceId,
            change: SettingChange,
        ) -> Result<DeviceSnapshot, ApplyError> {
            let mut rem = self.fail_remaining.lock().unwrap();
            if *rem > 0 {
                *rem -= 1;
                drop(rem);
                let current = self
                    .inner
                    .refresh()
                    .ok()
                    .and_then(|list| list.into_iter().find(|d| d.id() == device));
                return Err(ApplyError::failed_after_send(
                    CoreError::Protocol("no matching ATK RS7 reply for cmd 0x03".to_owned()),
                    current,
                ));
            }
            drop(rem);
            self.inner.apply(device, change)
        }

        fn packet_log(&self) -> Vec<PacketTraceEntry> {
            self.inner.packet_log()
        }

        fn clear_packet_log(&self) {
            self.inner.clear_packet_log();
        }
    }

    let fail_remaining = Arc::new(Mutex::new(0usize));
    let service = FlakyRevertService {
        inner: MockPeripheralService::new(),
        fail_remaining: fail_remaining.clone(),
    };
    service.set_dry_run(false);
    let mut config = AppConfig::default();
    let mut game = GameProfile::new("cs2", "CS2", "cs2.exe", r"C:\Games\cs2.exe");
    game.device_targets
        .insert(keyboard().as_str().to_owned(), 1);
    config.upsert_game_profile(game);
    config
        .default_targets
        .insert(keyboard().as_str().to_owned(), 0);
    let options = AppOptions::default().with_config(config);
    let (handle, app) = open_app_with(cx, service, options);

    // Edit slot 0 and slot 1 so switching between them emits real HID writes.
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");
    apply(cx, handle);
    let desktop_actuation = key_actuation(cx, &app, KEY_E);

    // Launch game: switches cleanly to slot 1.
    let running = HashSet::from(["cs2.exe".to_owned()]);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(1));
    // Make slot 1 distinct from slot 0 so reverting emits a write (KEY_E is still selected).
    click(cx, handle, "actuation-inc");
    apply(cx, handle);
    assert_ne!(key_actuation(cx, &app, KEY_E), desktop_actuation);

    // Close game with a single transient protocol failure on the first attempt.
    *fail_remaining.lock().unwrap() = 1;
    app.update(cx, |app, cx| app.handle_running_exes(&HashSet::new(), cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(1));
    assert!(cx.update(|cx| app.read(cx).banner().is_some()));

    // Next process poll automatically retries and reverts to Desktop without manual Refresh!
    app.update(cx, |app, cx| app.handle_running_exes(&HashSet::new(), cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(0));
    assert_eq!(key_actuation(cx, &app, KEY_E), desktop_actuation);
    assert!(cx.update(|cx| app.read(cx).banner().is_none()));
}

#[gpui_kit::test]
fn hardware_sync_detects_direct_keyboard_rgb_and_auto_saves_to_active_preset(
    cx: &mut TestAppContext,
) {
    use agnoperiph::app::HARDWARE_SYNC_INTERVAL;
    use agnoperiph::game_profiles::{AppConfig, GameProfile};
    use agnoperiph_core::Brightness;

    struct SharedMock(Arc<MockPeripheralService>);

    impl PeripheralService for SharedMock {
        fn is_dry_run(&self) -> bool {
            self.0.is_dry_run()
        }

        fn set_dry_run(&self, dry_run: bool) {
            self.0.set_dry_run(dry_run);
        }

        fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>> {
            self.0.refresh()
        }

        fn apply(
            &self,
            device: &DeviceId,
            change: SettingChange,
        ) -> Result<DeviceSnapshot, ApplyError> {
            self.0.apply(device, change)
        }

        fn packet_log(&self) -> Vec<PacketTraceEntry> {
            self.0.packet_log()
        }

        fn clear_packet_log(&self) {
            self.0.clear_packet_log();
        }

        fn sync_hardware_state(&self, device: &DeviceId) -> CoreResult<Option<DeviceSnapshot>> {
            self.0.sync_hardware_state(device)
        }
    }

    let service = Arc::new(MockPeripheralService::new());
    service.set_dry_run(false);
    let mut config = AppConfig::default();
    let mut game = GameProfile::new("cs2", "CS2", "cs2.exe", r"C:\Games\cs2.exe");
    game.device_targets
        .insert(keyboard().as_str().to_owned(), 1);
    config.upsert_game_profile(game);
    config
        .default_targets
        .insert(keyboard().as_str().to_owned(), 0);
    let options = AppOptions::default()
        .with_config(config)
        .with_hardware_watcher(true);
    let (handle, app) = open_app_with(cx, SharedMock(service.clone()), options);

    click(cx, handle, device_element_id(&keyboard()));
    open_tab(cx, handle, &app, KeyboardTab::Lighting);

    // Simulate the user pressing Fn + RGB directly on the keyboard (preset 13 @ 55%).
    let onboard_effect = RgbEffect::Preset {
        id: 13,
        color: RgbColor::new(0xFF, 0x20, 0x40),
        speed: 140,
        colorful: false,
    };
    let onboard_brightness = Brightness::new(55).unwrap();
    service.simulate_hardware_change(&keyboard(), |snap| {
        let zone0 = &mut snap.rgb.as_mut().unwrap().snapshot.zones[0];
        zone0.effect = onboard_effect;
        zone0.brightness = onboard_brightness;
    });

    // Advance the background hardware watcher clock — no manual Refresh clicked.
    cx.executor().advance_clock(HARDWARE_SYNC_INTERVAL);
    settle(cx, handle);

    // 1. Live UI snapshot updated automatically.
    let live_zone0 = keyboard_snapshot(cx, &app).rgb.unwrap().snapshot.zones[0];
    assert_eq!(live_zone0.effect, onboard_effect);
    assert_eq!(live_zone0.brightness, onboard_brightness);

    // 2. Active Desktop software preset (slot 0) auto-saved the keyboard's new RGB.
    cx.update(|cx| {
        let saved_zone0 = &app.read(cx).config().software_profiles[keyboard().as_str()].slots[0]
            .saved
            .rgb_zones[0];
        assert_eq!(saved_zone0.effect, onboard_effect);
        assert_eq!(saved_zone0.brightness, onboard_brightness);
    });

    // 3. Launching a game and closing it restores the auto-saved onboard RGB on Desktop.
    let running = HashSet::from(["cs2.exe".to_owned()]);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(1));
    // Give the game preset a different RGB so reverting actively writes RGB back.
    click(cx, handle, "rgb-0-preset-2");
    apply(cx, handle);
    assert_ne!(zone_effect(&keyboard_snapshot(cx, &app), 0), onboard_effect);

    app.update(cx, |app, cx| app.handle_running_exes(&HashSet::new(), cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(0));
    assert_eq!(zone_effect(&keyboard_snapshot(cx, &app), 0), onboard_effect);

    // 4. While the user has unsaved edits in the draft bar, auto-sync defers.
    click(cx, handle, "rgb-0-preset-5");
    assert!(is_dirty(cx, &app));
    let other_effect = RgbEffect::Preset {
        id: 8,
        color: RgbColor::new(0x10, 0xFF, 0x20),
        speed: 90,
        colorful: false,
    };
    service.simulate_hardware_change(&keyboard(), |snap| {
        snap.rgb.as_mut().unwrap().snapshot.zones[0].effect = other_effect;
    });
    cx.executor().advance_clock(HARDWARE_SYNC_INTERVAL);
    settle(cx, handle);
    // Raw snapshot was NOT overwritten while the draft is dirty.
    assert_eq!(zone_effect(&keyboard_snapshot(cx, &app), 0), onboard_effect);
}

#[gpui_kit::test]
fn hardware_sync_stops_while_the_window_is_closed(cx: &mut TestAppContext) {
    use agnoperiph::app::HARDWARE_SYNC_INTERVAL;

    struct CountingSync {
        inner: MockPeripheralService,
        syncs: Arc<AtomicUsize>,
    }

    impl PeripheralService for CountingSync {
        fn is_dry_run(&self) -> bool {
            self.inner.is_dry_run()
        }

        fn set_dry_run(&self, dry_run: bool) {
            self.inner.set_dry_run(dry_run);
        }

        fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>> {
            self.inner.refresh()
        }

        fn apply(
            &self,
            device: &DeviceId,
            change: SettingChange,
        ) -> Result<DeviceSnapshot, ApplyError> {
            self.inner.apply(device, change)
        }

        fn packet_log(&self) -> Vec<PacketTraceEntry> {
            self.inner.packet_log()
        }

        fn clear_packet_log(&self) {
            self.inner.clear_packet_log();
        }

        fn sync_hardware_state(&self, device: &DeviceId) -> CoreResult<Option<DeviceSnapshot>> {
            self.syncs.fetch_add(1, Ordering::Relaxed);
            self.inner.sync_hardware_state(device)
        }
    }

    let syncs = Arc::new(AtomicUsize::new(0));
    let service = CountingSync {
        inner: MockPeripheralService::new(),
        syncs: syncs.clone(),
    };
    let options = AppOptions::default().with_hardware_watcher(true);
    let (handle, app) = open_app_with(cx, service, options);
    let wait = |cx: &mut TestAppContext| {
        for _ in 0..3 {
            cx.executor().advance_clock(HARDWARE_SYNC_INTERVAL);
            settle(cx, handle);
        }
    };

    wait(cx);
    assert!(syncs.load(Ordering::Relaxed) > 0);

    app.update(cx, AgnoPeriphApp::detach_window);
    settle(cx, handle);
    let closed = syncs.load(Ordering::Relaxed);
    wait(cx);
    assert_eq!(syncs.load(Ordering::Relaxed), closed);

    // Opening the window syncs at once, without waiting for the next interval.
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| app.attach_window(window, cx));
    })
    .unwrap();
    settle(cx, handle);
    assert!(syncs.load(Ordering::Relaxed) > closed);
}

#[gpui_kit::test]
fn fn_edits_made_in_the_tray_are_saved_into_the_outgoing_preset(cx: &mut TestAppContext) {
    use agnoperiph::game_profiles::{AppConfig, GameProfile};

    let service = Arc::new(MockPeripheralService::new());
    service.set_dry_run(false);
    let mut config = AppConfig::default();
    let mut game = GameProfile::new("cs2", "CS2", "cs2.exe", r"C:\Games\cs2.exe");
    game.device_targets
        .insert(keyboard().as_str().to_owned(), 1);
    config.upsert_game_profile(game);
    config
        .default_targets
        .insert(keyboard().as_str().to_owned(), 0);
    let options = AppOptions::default()
        .with_config(config)
        .with_hardware_watcher(true);
    let (handle, app) = open_shared_app(cx, service.clone(), options);
    app.update(cx, AgnoPeriphApp::detach_window);

    // Fn + RGB pressed on the keyboard while AgnoPeriph sits in the tray.
    let fn_edit = |id: u8| {
        let effect = RgbEffect::Preset {
            id,
            color: RgbColor::new(0xFF, 0x20, 0x40),
            speed: 140,
            colorful: false,
        };
        service.simulate_hardware_change(&keyboard(), |snap| {
            snap.rgb.as_mut().unwrap().snapshot.zones[0].effect = effect;
        });
        effect
    };
    let saved_effect = |cx: &mut TestAppContext, slot: usize| {
        cx.update(|cx| {
            app.read(cx).config().software_profiles[keyboard().as_str()].slots[slot]
                .saved
                .rgb_zones[0]
                .effect
        })
    };

    let desktop = fn_edit(13);
    let running = HashSet::from(["cs2.exe".to_owned()]);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(1));
    assert_eq!(saved_effect(cx, 0), desktop);

    // A sync whose result never reached the app must not hide the next edit.
    let in_game = fn_edit(8);
    service.sync_hardware_state(&keyboard()).unwrap();
    app.update(cx, |app, cx| app.handle_running_exes(&HashSet::new(), cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(0));
    assert_eq!(saved_effect(cx, 1), in_game);
    assert_eq!(zone_effect(&keyboard_snapshot(cx, &app), 0), desktop);
}

#[gpui_kit::test]
fn copy_diagnostics_writes_device_state_error_and_hid_trace_to_clipboard(cx: &mut TestAppContext) {
    let (handle, _app) = open_app(cx, MockPeripheralService::new());

    // Trigger a dry-run write so the packet log has real TX frames, then copy from the open inspector.
    click(cx, handle, ("polling-rate", 500u64));
    apply(cx, handle);
    click(cx, handle, "inspector-copy-diagnostics");

    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("diagnostic report must be copied to clipboard");
    assert!(copied.contains("## AgnoPeriph Diagnostic Report"));
    assert!(copied.contains("### Selected Device"));
    assert!(copied.contains("Lamzu Atlantis"));
    assert!(copied.contains("### Recent HID Packet Trace"));
    assert!(copied.contains("TX OUTPUT"));
    assert!(!copied.contains("SN-"));
}

// ---- Progressive loading -------------------------------------------------------------

/// A mock whose listed devices stay loading until released.
fn held_mock(devices: &[DeviceId]) -> Arc<MockPeripheralService> {
    let service = Arc::new(MockPeripheralService::new());
    for device in devices {
        service.hold_details(device);
    }
    service
}

/// Lets a held read finish and waits for the app to ask for it again.
fn finish_reads(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    service: &MockPeripheralService,
    devices: &[DeviceId],
) {
    for device in devices {
        service.release_details(device);
    }
    cx.executor().advance_clock(LOAD_RETRY_INTERVAL);
    settle(cx, handle);
}

fn is_device_loading(
    cx: &mut TestAppContext,
    app: &Entity<AgnoPeriphApp>,
    device: &DeviceId,
) -> bool {
    cx.update(|cx| app.read(cx).is_device_loading(device))
}

fn timing_count(timing: &TimingLog, op: &str) -> usize {
    let marker = format!(" op={op} ");
    timing
        .lines()
        .iter()
        .filter(|line| line.contains(&marker))
        .count()
}

#[gpui_kit::test]
fn the_device_list_appears_before_the_full_reads_finish(cx: &mut TestAppContext) {
    let service = held_mock(&[mouse(), keyboard()]);
    service.set_unavailable(vec![UnavailableDevice::new(
        "1532-00c0",
        "Razer Viper V3 Pro",
        ConnectionKind::WirelessDongle24Ghz,
    )]);
    let timing = TimingLog::in_memory();
    let options = AppOptions::default().with_timing_log(timing.clone());
    let (handle, app) = open_shared_app(cx, service.clone(), options);

    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.devices().len(), 2);
        assert!(app.devices().iter().all(|d| d.is_loading));
        assert!(!app.is_loading(), "identification is over");
        assert_eq!(app.selected_device_id(), Some(&mouse()));
        assert_eq!(app.unavailable_devices().len(), 1);
        assert_eq!(app.current_slot(&mouse()), None);
        assert!(app.tray_model().devices.iter().all(|d| d.slots.is_empty()));
    });
    assert!(exists(cx, handle, device_element_id(&keyboard())));
    assert!(exists(cx, handle, "device-loading"));
    assert!(!exists(cx, handle, ("polling-rate", 1000u64)));
    assert!(!exists(cx, handle, ("profile", 0u64)));
    assert_eq!(timing_count(&timing, "first_device"), 1);
    assert_eq!(timing_count(&timing, "full_snapshot"), 0);

    // A device that has been read is usable while the other is still loading.
    finish_reads(cx, handle, &service, &[mouse()]);
    assert!(!is_device_loading(cx, &app, &mouse()));
    assert!(is_device_loading(cx, &app, &keyboard()));
    click(cx, handle, ("polling-rate", 500u64));
    apply(cx, handle);
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.banner(), None);
        let pointer = app.selected_device().unwrap().pointer.as_ref().unwrap();
        assert_eq!(pointer.snapshot.polling_rate, PollingRateHz::Hz500);
    });

    // Its battery is still polled.
    service.set_battery(
        &mouse(),
        BatteryStatus::new(Some(42), None, ChargingState::Discharging, true),
    );
    app.update(cx, AgnoPeriphApp::poll_batteries_now);
    settle(cx, handle);
    cx.update(|cx| {
        let battery = app.read(cx).device(&mouse()).unwrap().battery;
        assert_eq!(battery.and_then(|b| b.percentage), Some(42));
    });
    assert_eq!(timing_count(&timing, "full_snapshot"), 0);

    finish_reads(cx, handle, &service, &[keyboard()]);
    assert!(!cx.update(|cx| app.read(cx).has_loading_devices()));
    assert_eq!(timing_count(&timing, "first_device"), 1);
    assert_eq!(timing_count(&timing, "full_snapshot"), 1);
}

#[gpui_kit::test]
fn a_game_switch_waits_for_a_device_that_is_still_loading(cx: &mut TestAppContext) {
    use agnoperiph::game_profiles::{AppConfig, GameProfile};

    let service = held_mock(&[keyboard()]);
    let system = Arc::new(RecordingSystem::new());
    let mut config = AppConfig::default();
    let mut game = GameProfile::new("cs2", "CS2", "cs2.exe", r"C:\Games\cs2.exe");
    game.device_targets.insert(mouse().as_str().to_owned(), 1);
    game.device_targets
        .insert(keyboard().as_str().to_owned(), 1);
    config.upsert_game_profile(game);
    let options = AppOptions::default()
        .with_config(config)
        .with_system(system.clone());
    let (handle, app) = open_shared_app(cx, service.clone(), options);

    let running = HashSet::from(["cs2.exe".to_owned()]);
    for _ in 0..2 {
        app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
        settle(cx, handle);
    }
    assert_eq!(active_slot(cx, &app, &mouse()), Some(1));
    cx.update(|cx| {
        let app = app.read(cx);
        assert!(!app.has_pending_writes());
        assert!(
            !app.config()
                .software_profiles
                .contains_key(keyboard().as_str()),
            "no preset is made up for a keyboard that hasn't been read"
        );
    });
    // The one notification waits for the keyboard too.
    assert_eq!(system.take(), Vec::<(String, String)>::new());

    finish_reads(cx, handle, &service, &[keyboard()]);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);

    assert_eq!(active_slot(cx, &app, &keyboard()), Some(1));
    let sent = system.take();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].1.contains("Lamzu Atlantis"), "{}", sent[0].1);
    assert!(sent[0].1.contains("ATK RS7"), "{}", sent[0].1);
}

#[gpui_kit::test]
fn software_presets_ignore_a_keyboard_that_is_loading_or_unread(cx: &mut TestAppContext) {
    let service = Arc::new(MockPeripheralService::new());
    service.set_dry_run(false);
    let (handle, app) = open_shared_app(cx, service.clone(), AppOptions::default());
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");
    apply(cx, handle);
    let saved = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            format!(
                "{:?}",
                app.read(cx).config().software_profiles[keyboard().as_str()]
            )
        })
    };
    let good = saved(cx);
    let switch = |cx: &mut TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.request_tray_profile_switch(&keyboard(), 2, window, cx);
            });
        })
        .unwrap();
        settle(cx, handle);
    };

    service.hold_details(&keyboard());
    app.update(cx, AgnoPeriphApp::refresh);
    settle(cx, handle);
    switch(cx);
    app.update(cx, AgnoPeriphApp::sync_hardware_now);
    settle(cx, handle);
    assert!(!cx.update(|cx| app.read(cx).has_pending_writes()));
    assert_eq!(saved(cx), good);

    // A read that fails outright ends in an error state, not in loading.
    service.fail_details(&keyboard(), Some("timed out waiting for a reply"));
    finish_reads(cx, handle, &service, &[keyboard()]);
    assert!(!is_device_loading(cx, &app, &keyboard()));
    assert!(!exists(cx, handle, "device-loading"));
    assert!(!exists(cx, handle, key_id(KEY_E)));
    assert!(!exists(cx, handle, ("preset", 0u64)));
    assert_eq!(keyboard_snapshot(cx, &app).warnings.len(), 1);
    switch(cx);
    assert!(cx.update(|cx| app.read(cx).banner().is_some()));
    assert_eq!(saved(cx), good);

    service.fail_details(&keyboard(), None);
    app.update(cx, AgnoPeriphApp::refresh);
    settle(cx, handle);
    switch(cx);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(2));
}

#[gpui_kit::test]
fn a_device_lost_during_its_full_read_is_rescanned(cx: &mut TestAppContext) {
    let service = Arc::new(MockPeripheralService::new());
    service.fail_details(&keyboard(), Some("The device is not connected."));
    let (handle, app) = open_shared_app(cx, service.clone(), AppOptions::default());
    assert!(!is_device_loading(cx, &app, &keyboard()));
    assert_eq!(keyboard_snapshot(cx, &app).warnings.len(), 1);

    service.fail_details(&keyboard(), None);
    cx.executor().advance_clock(Duration::from_millis(1200));
    settle(cx, handle);

    assert_eq!(keyboard_snapshot(cx, &app).warnings, []);
    assert!(keyboard_snapshot(cx, &app).hall_effect.is_some());
}

#[gpui_kit::test]
fn a_hotplug_refresh_keeps_edits_selection_and_tab_while_loading(cx: &mut TestAppContext) {
    let service = Arc::new(MockPeripheralService::new());
    let (handle, app) = open_shared_app(cx, service.clone(), AppOptions::default());
    click(cx, handle, device_element_id(&keyboard()));
    open_tab(cx, handle, &app, KeyboardTab::Lighting);
    click(cx, handle, "rgb-0-preset-5");
    let edits = cx.update(|cx| app.read(cx).pending_changes());
    assert_ne!(edits, []);

    service.hold_details(&keyboard());
    service.unplug(&mouse());
    scan_twice(cx, handle, &app);

    assert!(is_device_loading(cx, &app, &keyboard()));
    assert_eq!(selected_id(cx, &app), Some(keyboard()));
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.keyboard_tab(), KeyboardTab::Lighting);
        assert_eq!(app.pending_changes(), edits);
        assert!(app.can_undo_draft());
        assert!(!app.can_apply());
    });
    assert!(exists(cx, handle, "device-loading"));
    assert!(!exists(cx, handle, "dirty-apply"));
    app.update(cx, AgnoPeriphApp::undo_draft);
    assert!(is_dirty(cx, &app), "nothing changes while loading");

    finish_reads(cx, handle, &service, &[keyboard()]);
    cx.update(|cx| {
        let app = app.read(cx);
        assert_eq!(app.keyboard_tab(), KeyboardTab::Lighting);
        assert_eq!(app.pending_changes(), edits);
        assert!(app.can_undo_draft());
        assert!(app.can_apply());
    });
    assert!(exists(cx, handle, "dirty-apply"));
}

#[gpui_kit::test]
fn parked_edits_survive_their_device_returning_still_loading(cx: &mut TestAppContext) {
    let service = Arc::new(MockPeripheralService::new());
    let (handle, app) = open_shared_app(cx, service.clone(), AppOptions::default());
    click(cx, handle, device_element_id(&keyboard()));
    click(cx, handle, key_id(KEY_E));
    click(cx, handle, "actuation-inc");
    let edits = cx.update(|cx| app.read(cx).pending_changes());

    service.unplug(&keyboard());
    scan_twice(cx, handle, &app);
    service.hold_details(&keyboard());
    service.plug_in(&keyboard());
    scan_twice(cx, handle, &app);

    assert!(is_device_loading(cx, &app, &keyboard()));
    assert!(cx.update(|cx| app.read(cx).has_unsaved(&keyboard())));
    click(cx, handle, device_element_id(&keyboard()));
    assert!(is_dirty(cx, &app));
    assert!(!exists(cx, handle, "dirty-apply"));

    finish_reads(cx, handle, &service, &[keyboard()]);
    assert_eq!(cx.update(|cx| app.read(cx).pending_changes()), edits);
}

/// Counts the full reads and hardware syncs the app asks for on one device.
struct CountingLoads {
    inner: Arc<MockPeripheralService>,
    loads: Arc<AtomicUsize>,
    syncs: Arc<AtomicUsize>,
}

impl PeripheralService for CountingLoads {
    fn is_dry_run(&self) -> bool {
        self.inner.is_dry_run()
    }

    fn set_dry_run(&self, dry_run: bool) {
        self.inner.set_dry_run(dry_run);
    }

    fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>> {
        self.inner.refresh()
    }

    fn identify(&self, found: &mut dyn FnMut(&DeviceSnapshot)) -> CoreResult<Vec<DeviceSnapshot>> {
        self.inner.identify(found)
    }

    fn load_device(&self, device: &DeviceId) -> CoreResult<Option<DeviceSnapshot>> {
        if *device == keyboard() {
            self.loads.fetch_add(1, Ordering::Relaxed);
        }
        self.inner.load_device(device)
    }

    fn apply(
        &self,
        device: &DeviceId,
        change: SettingChange,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.inner.apply(device, change)
    }

    fn sync_hardware_state(&self, device: &DeviceId) -> CoreResult<Option<DeviceSnapshot>> {
        if *device == keyboard() {
            self.syncs.fetch_add(1, Ordering::Relaxed);
        }
        self.inner.sync_hardware_state(device)
    }

    fn packet_log(&self) -> Vec<PacketTraceEntry> {
        self.inner.packet_log()
    }

    fn clear_packet_log(&self) {
        self.inner.clear_packet_log();
    }
}

#[gpui_kit::test]
fn a_newer_refresh_replaces_the_reads_still_waiting(cx: &mut TestAppContext) {
    let mock = held_mock(&[keyboard()]);
    let loads = Arc::new(AtomicUsize::new(0));
    let syncs = Arc::new(AtomicUsize::new(0));
    let service = CountingLoads {
        inner: mock.clone(),
        loads: loads.clone(),
        syncs: syncs.clone(),
    };
    let (handle, app) = open_app(cx, service);
    click(cx, handle, device_element_id(&keyboard()));
    // One interval asks again once for each refresh that is still waiting.
    let reads_per_interval = |cx: &mut TestAppContext| {
        let before = loads.load(Ordering::Relaxed);
        cx.executor().advance_clock(LOAD_RETRY_INTERVAL);
        settle(cx, handle);
        loads.load(Ordering::Relaxed) - before
    };
    assert_eq!(reads_per_interval(cx), 1);

    app.update(cx, AgnoPeriphApp::refresh);
    settle(cx, handle);
    assert_eq!(reads_per_interval(cx), 1);

    click(cx, handle, "dry-run");
    click(cx, handle, "ok");
    assert!(!cx.update(|cx| app.read(cx).is_dry_run()));
    assert_eq!(reads_per_interval(cx), 1);

    // Nothing polls or syncs the keyboard until it has been read.
    app.update(cx, AgnoPeriphApp::sync_hardware_now);
    settle(cx, handle);
    assert_eq!(syncs.load(Ordering::Relaxed), 0);
    assert!(!cx.update(|cx| app.read(cx).is_live_polling()));

    finish_reads(cx, handle, &mock, &[keyboard()]);
    assert!(!is_device_loading(cx, &app, &keyboard()));
    assert!(cx.update(|cx| app.read(cx).is_live_polling()));
    app.update(cx, AgnoPeriphApp::sync_hardware_now);
    settle(cx, handle);
    assert_eq!(syncs.load(Ordering::Relaxed), 1);
    assert_eq!(reads_per_interval(cx), 0);
}

/// One background scan; a change only counts on its second sighting.
fn scan_twice(cx: &mut TestAppContext, handle: AnyWindowHandle, app: &Entity<AgnoPeriphApp>) {
    for _ in 0..2 {
        app.update(cx, AgnoPeriphApp::scan_devices_now);
        settle(cx, handle);
    }
}

fn device_count(cx: &mut TestAppContext, app: &Entity<AgnoPeriphApp>) -> usize {
    cx.update(|cx| app.read(cx).devices().len())
}

#[gpui_kit::test]
fn plugging_and_unplugging_updates_the_list_without_refresh(cx: &mut TestAppContext) {
    let service = Arc::new(MockPeripheralService::new());
    let (handle, app) = open_shared_app(cx, service.clone(), AppOptions::default());

    service.unplug(&mouse());
    // A single sighting could be a USB reset, so nothing changes yet.
    app.update(cx, AgnoPeriphApp::scan_devices_now);
    settle(cx, handle);
    assert_eq!(device_count(cx, &app), 2);

    app.update(cx, AgnoPeriphApp::scan_devices_now);
    settle(cx, handle);
    assert_eq!(device_count(cx, &app), 1);
    assert!(!exists(cx, handle, device_element_id(&mouse())));
    cx.update(|cx| assert_eq!(app.read(cx).selected_device_id(), Some(&keyboard())));

    service.plug_in(&mouse());
    scan_twice(cx, handle, &app);
    assert!(exists(cx, handle, device_element_id(&mouse())));
    cx.update(|cx| assert_eq!(app.read(cx).selected_device_id(), Some(&keyboard())));
}

#[gpui_kit::test]
fn background_rescans_keep_unfinished_edits(cx: &mut TestAppContext) {
    let service = Arc::new(MockPeripheralService::new());
    let (handle, app) = open_shared_app(cx, service.clone(), AppOptions::default());
    let unsaved = |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).pending_changes().len());

    // A half-made key pair survives another device leaving.
    click(cx, handle, device_element_id(&keyboard()));
    pick_paired_type(cx, handle, "paired-mode-rs");
    click(cx, handle, "paired-pick-first");
    service.unplug(&mouse());
    scan_twice(cx, handle, &app);
    assert_eq!(device_count(cx, &app), 1);
    assert!(exists(cx, handle, "paired-pick-hint"));

    // Staged edits survive their own device being unplugged and plugged back in.
    service.plug_in(&mouse());
    scan_twice(cx, handle, &app);
    click(cx, handle, device_element_id(&mouse()));
    click(cx, handle, ("polling-rate", 500u64));
    assert_eq!(unsaved(cx), 1);
    service.unplug(&mouse());
    scan_twice(cx, handle, &app);
    service.plug_in(&mouse());
    scan_twice(cx, handle, &app);
    click(cx, handle, device_element_id(&mouse()));
    assert_eq!(unsaved(cx), 1);
}

#[gpui_kit::test]
fn battery_poll_updates_the_level_and_alerts_once(cx: &mut TestAppContext) {
    let service = Arc::new(MockPeripheralService::new());
    let system = Arc::new(RecordingSystem::new());
    let options = AppOptions::default().with_system(system.clone());
    let (handle, app) = open_shared_app(cx, service.clone(), options);
    click(cx, handle, ("polling-rate", 500u64));
    system.take();

    service.set_battery(
        &mouse(),
        BatteryStatus::new(Some(9), None, ChargingState::Discharging, true),
    );
    for _ in 0..2 {
        app.update(cx, AgnoPeriphApp::poll_batteries_now);
        settle(cx, handle);
    }

    cx.update(|cx| {
        let app = app.read(cx);
        let device = app.device(&mouse()).unwrap();
        assert_eq!(device.battery.and_then(|b| b.percentage), Some(9));
        assert_eq!(app.pending_changes().len(), 1, "a poll must not drop edits");
    });
    let sent = system.take();
    assert_eq!(sent.len(), 1, "expected one low battery alert: {sent:?}");
}

#[gpui_kit::test]
fn a_device_that_will_not_open_is_listed_and_retried(cx: &mut TestAppContext) {
    let service = Arc::new(MockPeripheralService::new());
    service.set_unavailable(vec![UnavailableDevice::new(
        "1532-00c0",
        "Razer Viper V3 Pro",
        ConnectionKind::WirelessDongle24Ghz,
    )]);
    let (handle, app) = open_shared_app(cx, service.clone(), AppOptions::default());
    assert!(exists(cx, handle, unavailable_element_id("1532-00c0")));
    assert!(exists(cx, handle, "unavailable-note"));

    app.update(cx, AgnoPeriphApp::retry_unavailable_now);
    settle(cx, handle);
    assert!(exists(cx, handle, unavailable_element_id("1532-00c0")));

    service.release_unavailable();
    app.update(cx, AgnoPeriphApp::retry_unavailable_now);
    settle(cx, handle);
    assert!(!exists(cx, handle, unavailable_element_id("1532-00c0")));
    assert!(!exists(cx, handle, "unavailable-note"));
}

#[gpui_kit::test]
fn the_watcher_notices_an_unplugged_device_by_itself(cx: &mut TestAppContext) {
    let service = Arc::new(MockPeripheralService::new());
    let options = AppOptions::default().with_hardware_watcher(true);
    let (handle, app) = open_shared_app(cx, service.clone(), options);

    service.unplug(&mouse());
    for _ in 0..2 {
        cx.executor().advance_clock(DEVICE_SCAN_INTERVAL);
        settle(cx, handle);
    }
    assert_eq!(device_count(cx, &app), 1);
}

#[gpui_kit::test]
fn a_background_rescan_leaves_a_hand_picked_preset_alone_during_a_game(cx: &mut TestAppContext) {
    let service = Arc::new(MockPeripheralService::new());
    // A rescan reads back what the device stores, which dry run never changes.
    service.set_dry_run(false);
    let system = Arc::new(RecordingSystem::new());
    let options = AppOptions::default().with_system(system.clone());
    let (handle, app) = open_shared_app(cx, service.clone(), options);

    click(cx, handle, "nav-game-profiles");
    type_into(cx, handle, "manual-game-name", "VALORANT");
    type_into(cx, handle, "manual-game-exe", "VALORANT-Win64-Shipping.exe");
    click(cx, handle, "add-manual-game");
    click(cx, handle, format!("target-{}-1", mouse()));

    let running = HashSet::from(["valorant-win64-shipping.exe".to_owned()]);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(1));
    request_switch(cx, handle, &app, &mouse(), 2);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(2));
    system.take();

    service.unplug(&keyboard());
    scan_twice(cx, handle, &app);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);

    assert_eq!(active_slot(cx, &app, &mouse()), Some(2));
    assert_eq!(system.take(), Vec::<(String, String)>::new());
}

/// How far the face of a keycap sits below the top of its footprint.
fn cap_depth(cx: &mut TestAppContext, handle: AnyWindowHandle, key: u16) -> Pixels {
    cx.update_window(handle, |_, window, _| {
        let footprint = window.find(key_id(key)).bounds().origin.y;
        window
            .within(key_id(key))
            .find("cap-face")
            .bounds()
            .origin
            .y
            - footprint
    })
    .unwrap()
}

fn wait(cx: &mut TestAppContext, handle: AnyWindowHandle, millis: u64) {
    cx.executor().advance_clock(Duration::from_millis(millis));
    settle(cx, handle);
}

#[gpui_kit::test]
fn a_keycap_travels_down_and_back_up(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    click(cx, handle, device_element_id(&keyboard()));
    let up = cap_depth(cx, handle, KEY_Q);

    click(cx, handle, key_id(KEY_Q));
    wait(cx, handle, 20);
    let on_the_way = cap_depth(cx, handle, KEY_Q);
    wait(cx, handle, 100);
    let down = cap_depth(cx, handle, KEY_Q);
    assert!(
        up < on_the_way && on_the_way < down,
        "{up:?} {on_the_way:?} {down:?}"
    );

    // Coming back to the tab shows the key already down.
    open_tab(cx, handle, &app, KeyboardTab::Lighting);
    open_tab(cx, handle, &app, KeyboardTab::Triggers);
    assert_eq!(cap_depth(cx, handle, KEY_Q), down);

    click(cx, handle, key_id(KEY_Q));
    wait(cx, handle, 20);
    assert!(cap_depth(cx, handle, KEY_Q) > up, "release takes time too");
    wait(cx, handle, 150);
    assert_eq!(cap_depth(cx, handle, KEY_Q), up);
}

#[gpui_kit::test]
fn keycaps_jump_under_reduced_motion(cx: &mut TestAppContext) {
    let (handle, _app) = open_app(cx, MockPeripheralService::new());
    cx.update(|cx| cx.set_reduce_motion(true));
    click(cx, handle, device_element_id(&keyboard()));
    let up = cap_depth(cx, handle, KEY_Q);

    click(cx, handle, key_id(KEY_Q));
    let at_once = cap_depth(cx, handle, KEY_Q);
    wait(cx, handle, 200);
    assert!(at_once > up);
    assert_eq!(cap_depth(cx, handle, KEY_Q), at_once);
}

#[gpui_kit::test]
fn switching_keyboards_does_not_replay_the_old_selection(cx: &mut TestAppContext) {
    let (handle, _app) = open_app(cx, MockPeripheralService::multi_brand());
    click(cx, handle, device_element_id(&keyboard()));
    let up = cap_depth(cx, handle, KEY_Q);
    click(cx, handle, key_id(KEY_Q));
    wait(cx, handle, 200);

    click(
        cx,
        handle,
        device_element_id(&DeviceId::new(MOCK_WOOTING_ID)),
    );
    // The same matrix position on another keyboard starts at rest, not on its way up.
    assert_eq!(cap_depth(cx, handle, KEY_Q), up);
}

/// Writes the config to a real file and reports each finished save.
struct DiskSystem {
    path: std::path::PathBuf,
    finished: std::sync::mpsc::Sender<()>,
}

impl agnoperiph::system::SystemIntegration for DiskSystem {
    fn set_start_with_windows(&self, _enabled: bool, _minimized: bool) -> Result<(), String> {
        Ok(())
    }

    fn is_start_with_windows_enabled(&self) -> bool {
        false
    }

    fn save_config(&self, config: &agnoperiph::game_profiles::AppConfig) -> Result<(), String> {
        let result = config.save_to(&self.path);
        let _ = self.finished.send(());
        result
    }

    fn send_notification(&self, _title: &str, _body: &str) -> Result<(), String> {
        Ok(())
    }

    fn open_url(&self, _url: &str) -> Result<(), String> {
        Ok(())
    }

    fn launch_installer(&self, _path: &std::path::Path) -> Result<bool, String> {
        Ok(false)
    }
}

#[gpui_kit::test]
fn damaged_config_is_not_saved_over_until_the_user_replaces_it(cx: &mut TestAppContext) {
    use agnoperiph::game_profiles::AppConfig;

    let dir = std::env::temp_dir().join(format!("agnoperiph-damaged-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    let damaged = br#"{"auto_switch_enabled": false, "game_profiles": [{"id": "cs2""#;
    std::fs::write(&path, damaged).unwrap();
    let error = AppConfig::load(Some(&path)).unwrap_err();

    let (finished, saves) = std::sync::mpsc::channel();
    let system = Arc::new(DiskSystem {
        path: path.clone(),
        finished,
    });
    let options = AppOptions::default()
        .with_system(system)
        .with_config_error(Some(error));
    let (handle, app) = open_app_with(cx, MockPeripheralService::new(), options);

    // The notice outlives the first device scan, and a changed setting stays in memory.
    assert!(exists(cx, handle, "config-replace"));
    app.update(cx, |app, cx| app.set_close_to_tray(false, cx));
    settle(cx, handle);
    // Saves run on their own thread, so give a wrongly started one time to finish.
    assert!(saves.recv_timeout(Duration::from_millis(200)).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), damaged);

    click(cx, handle, "config-replace");
    saves
        .recv_timeout(Duration::from_secs(5))
        .expect("replacing the file saves the config");
    assert!(!AppConfig::load(Some(&path)).unwrap().close_to_tray);
    assert_eq!(std::fs::read(dir.join("config.json.bak")).unwrap(), damaged);
    assert!(!exists(cx, handle, "config-replace"));
    let _ = std::fs::remove_dir_all(dir);
}

#[gpui_kit::test]
fn unreadable_config_offers_no_replacement_and_is_never_saved_over(cx: &mut TestAppContext) {
    use agnoperiph::game_profiles::ConfigLoadError;

    let dir = std::env::temp_dir().join(format!("agnoperiph-unreadable-{}", std::process::id()));
    let path = dir.join("config.json");
    let error = ConfigLoadError::Unreadable {
        path: path.clone(),
        reason: "Access is denied.".to_owned(),
    };
    let (finished, saves) = std::sync::mpsc::channel();
    // Nothing should be written to this path: a save would be reported on the channel.
    let system = Arc::new(DiskSystem { path, finished });
    let options = AppOptions::default()
        .with_system(system)
        .with_config_error(Some(error));
    let (handle, app) = open_app_with(cx, MockPeripheralService::new(), options);

    assert!(!exists(cx, handle, "config-replace"));
    app.update(cx, |app, cx| app.set_close_to_tray(false, cx));
    settle(cx, handle);
    assert!(saves.recv_timeout(Duration::from_millis(200)).is_err());
    cx.update(|cx| assert!(app.read(cx).config_load_error().is_some()));
}

#[gpui_kit::test]
fn a_game_switch_writes_to_both_devices_at_once(cx: &mut TestAppContext) {
    let (handle, app) = open_app(cx, MockPeripheralService::new());
    app.update(cx, |app, cx| {
        let id = app.add_game_profile("Valorant", "VALORANT-Win64-Shipping.exe", "", cx);
        app.set_game_target(Some(&id), &mouse(), Some(1), cx);
        app.set_game_target(Some(&id), &keyboard(), Some(3), cx);
    });

    let running = HashSet::from(["valorant-win64-shipping.exe".to_owned()]);
    app.update(cx, |app, cx| {
        app.handle_running_exes(&running, cx);
        // Neither write has had a chance to finish.
        assert!(app.is_write_in_flight(&mouse()));
        assert!(app.is_write_in_flight(&keyboard()));
    });
    settle(cx, handle);

    cx.update(|cx| {
        let app = app.read(cx);
        assert!(!app.has_pending_writes());
        assert_eq!(app.current_slot(&mouse()), Some(1));
        assert_eq!(app.current_slot(&keyboard()), Some(3));
    });
}

// ---- Switch latency ------------------------------------------------------------------

/// A mock that leaves a switch unconfirmed until it is read back, as the live service does,
/// and records the order of both.
struct DeferringService {
    inner: MockPeripheralService,
    events: Arc<Mutex<Vec<String>>>,
    unconfirmed: Mutex<BTreeSet<DeviceId>>,
    /// Makes every read-back report a lost device.
    loses_read_back: bool,
}

impl DeferringService {
    fn new() -> (Self, Arc<Mutex<Vec<String>>>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let inner = MockPeripheralService::new();
        inner.set_dry_run(false);
        let service = Self {
            inner,
            events: events.clone(),
            unconfirmed: Mutex::default(),
            loses_read_back: false,
        };
        (service, events)
    }

    fn record(&self, event: &str, device: &DeviceId) {
        let name = if *device == mouse() {
            "mouse"
        } else {
            "keyboard"
        };
        self.events.lock().unwrap().push(format!("{event} {name}"));
    }
}

impl PeripheralService for DeferringService {
    fn is_dry_run(&self) -> bool {
        self.inner.is_dry_run()
    }

    fn set_dry_run(&self, dry_run: bool) {
        self.inner.set_dry_run(dry_run);
    }

    fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>> {
        self.unconfirmed.lock().unwrap().clear();
        self.inner.refresh()
    }

    fn apply(
        &self,
        device: &DeviceId,
        change: SettingChange,
    ) -> Result<DeviceSnapshot, ApplyError> {
        self.inner.apply(device, change)
    }

    fn apply_switch(
        &self,
        device: &DeviceId,
        changes: Vec<SettingChange>,
    ) -> (Option<DeviceSnapshot>, Option<(usize, usize, ApplyError)>) {
        self.record("switch", device);
        let (mut snapshot, failure) = self.inner.apply_batch(device, changes);
        if let Some(snapshot) = snapshot.as_mut() {
            self.unconfirmed.lock().unwrap().insert(device.clone());
            snapshot.is_unconfirmed = true;
        }
        (snapshot, failure)
    }

    fn read_back(&self, device: &DeviceId) -> CoreResult<DeviceSnapshot> {
        self.record("read", device);
        self.unconfirmed.lock().unwrap().remove(device);
        let mut snapshot = self
            .inner
            .read_hardware_state(device)?
            .ok_or_else(|| CoreError::DeviceNotFound(device.to_string()))?;
        if self.loses_read_back {
            snapshot
                .warnings
                .push(DeviceWarning::new("Pointer", "device disconnected"));
        }
        Ok(snapshot)
    }

    fn read_hardware_state(&self, device: &DeviceId) -> CoreResult<Option<DeviceSnapshot>> {
        let mut snapshot = self.inner.read_hardware_state(device)?;
        if let Some(snapshot) = snapshot.as_mut() {
            snapshot.is_unconfirmed = self.unconfirmed.lock().unwrap().contains(device);
        }
        Ok(snapshot)
    }

    fn packet_log(&self) -> Vec<PacketTraceEntry> {
        self.inner.packet_log()
    }

    fn clear_packet_log(&self) {
        self.inner.clear_packet_log();
    }
}

/// A game that switches both devices, with a desktop preset for the mouse.
fn switching_config() -> agnoperiph::game_profiles::AppConfig {
    use agnoperiph::game_profiles::{AppConfig, GameProfile};

    let mut config = AppConfig::default();
    let mut game = GameProfile::new("cs2", "CS2", "cs2.exe", r"C:\Games\cs2.exe");
    game.device_targets.insert(mouse().as_str().to_owned(), 1);
    game.device_targets
        .insert(keyboard().as_str().to_owned(), 3);
    config.upsert_game_profile(game);
    config
        .default_targets
        .insert(mouse().as_str().to_owned(), 0);
    config
}

fn events_of(events: &Mutex<Vec<String>>, device: &str) -> Vec<String> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event.ends_with(device))
        .cloned()
        .collect()
}

/// Settles, then lets the read-backs a profile switch put off run.
fn settle_read_backs(cx: &mut TestAppContext, handle: AnyWindowHandle) {
    settle(cx, handle);
    cx.executor().advance_clock(READ_BACK_SETTLE);
    settle(cx, handle);
}

fn has_unconfirmed(cx: &mut TestAppContext, app: &Entity<AgnoPeriphApp>) -> bool {
    cx.update(|cx| app.read(cx).devices().iter().any(|d| d.is_unconfirmed))
}

#[gpui_kit::test]
fn a_game_switch_logs_each_devices_last_write_and_reads_back_afterwards(cx: &mut TestAppContext) {
    let (service, events) = DeferringService::new();
    let timing = TimingLog::in_memory();
    let options = AppOptions::default()
        .with_config(switching_config())
        .with_timing_log(timing.clone());
    let (handle, app) = open_app_with(cx, service, options);
    let running = HashSet::from(["cs2.exe".to_owned()]);

    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle_read_backs(cx, handle);

    for device in ["mouse", "keyboard"] {
        assert_eq!(
            events_of(&events, device),
            [format!("switch {device}"), format!("read {device}")]
        );
    }
    assert!(!has_unconfirmed(cx, &app));
    let lines: Vec<String> = timing
        .lines()
        .into_iter()
        .filter(|line| line.contains(" op=switch_write "))
        .collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    for model in ["Lamzu Atlantis", "ATK RS7"] {
        let line = lines.iter().find(|line| line.contains(model));
        assert!(
            line.is_some_and(|line| line.contains(" ok=true ")),
            "{model}: {lines:?}"
        );
    }
}

#[gpui_kit::test]
fn a_switch_reads_back_only_once_the_device_is_left_alone(cx: &mut TestAppContext) {
    let (service, events) = DeferringService::new();
    let options = AppOptions::default().with_config(switching_config());
    let (handle, app) = open_app_with(cx, service, options);
    let running = HashSet::from(["cs2.exe".to_owned()]);

    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    // The full read waits, so a switch right back is not held behind it.
    assert_eq!(events_of(&events, "keyboard"), ["switch keyboard"]);
    assert!(has_unconfirmed(cx, &app));
    assert!(cx.update(|cx| !app.read(cx).has_pending_writes()));

    cx.executor().advance_clock(READ_BACK_SETTLE);
    settle(cx, handle);
    assert_eq!(
        events_of(&events, "keyboard"),
        ["switch keyboard", "read keyboard"]
    );
    assert!(!has_unconfirmed(cx, &app));
}

#[gpui_kit::test]
fn a_game_that_closes_mid_switch_is_reverted_before_the_one_read_back(cx: &mut TestAppContext) {
    let (service, events) = DeferringService::new();
    let system = Arc::new(RecordingSystem::new());
    let timing = TimingLog::in_memory();
    let options = AppOptions::default()
        .with_config(switching_config())
        .with_system(system.clone())
        .with_timing_log(timing.clone());
    let (handle, app) = open_app_with(cx, service, options);
    let running = HashSet::from(["cs2.exe".to_owned()]);

    app.update(cx, |app, cx| {
        app.handle_running_exes(&running, cx);
        app.handle_running_exes(&HashSet::new(), cx);
    });
    settle_read_backs(cx, handle);

    assert_eq!(
        events_of(&events, "mouse"),
        ["switch mouse", "switch mouse", "read mouse"]
    );
    assert_eq!(active_slot(cx, &app, &mouse()), Some(0));
    assert!(!has_unconfirmed(cx, &app));
    let sent = system.take();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, "Desktop / Default — Presets restored");
    // The mouse answered both detections.
    let mouse_lines = timing
        .lines()
        .iter()
        .filter(|line| line.contains(" op=switch_write ") && line.contains("Lamzu Atlantis"))
        .count();
    assert_eq!(mouse_lines, 2);
}

#[gpui_kit::test]
fn a_refresh_during_a_switch_leaves_nothing_unconfirmed(cx: &mut TestAppContext) {
    let (service, _) = DeferringService::new();
    let options = AppOptions::default().with_config(switching_config());
    let (handle, app) = open_app_with(cx, service, options);
    let running = HashSet::from(["cs2.exe".to_owned()]);

    app.update(cx, |app, cx| {
        app.handle_running_exes(&running, cx);
        app.refresh(cx);
    });
    settle_read_backs(cx, handle);

    assert!(!has_unconfirmed(cx, &app));
    assert!(cx.update(|cx| !app.read(cx).has_pending_writes()));
}

#[gpui_kit::test]
fn a_device_lost_during_its_read_back_is_reported(cx: &mut TestAppContext) {
    let (mut service, events) = DeferringService::new();
    service.loses_read_back = true;
    let options = AppOptions::default().with_config(switching_config());
    let (handle, app) = open_app_with(cx, service, options);
    let running = HashSet::from(["cs2.exe".to_owned()]);

    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle_read_backs(cx, handle);

    assert!(cx.update(|cx| app.read(cx).banner().is_some()));
    assert!(!has_unconfirmed(cx, &app));
    assert_eq!(
        events_of(&events, "mouse"),
        ["switch mouse", "read mouse"],
        "a failed read-back is not repeated"
    );
}

type Notify = Box<dyn Fn() + Send>;

/// Hands the test the callback a real foreground hook would call.
#[derive(Default)]
struct HookedSystem {
    on_change: Mutex<Option<Notify>>,
}

impl HookedSystem {
    fn change_foreground(&self) {
        (self.on_change.lock().unwrap().as_ref().expect("hooked"))();
    }
}

impl agnoperiph::system::SystemIntegration for HookedSystem {
    fn set_start_with_windows(&self, _enabled: bool, _minimized: bool) -> Result<(), String> {
        Ok(())
    }

    fn is_start_with_windows_enabled(&self) -> bool {
        false
    }

    fn save_config(&self, _config: &agnoperiph::game_profiles::AppConfig) -> Result<(), String> {
        Ok(())
    }

    fn send_notification(&self, _title: &str, _body: &str) -> Result<(), String> {
        Ok(())
    }

    fn open_url(&self, _url: &str) -> Result<(), String> {
        Ok(())
    }

    fn launch_installer(&self, _path: &std::path::Path) -> Result<bool, String> {
        Ok(false)
    }

    fn watch_foreground(&self, on_change: Notify) -> Option<agnoperiph::system::ForegroundWatch> {
        *self.on_change.lock().unwrap() = Some(on_change);
        Some(Box::new(()))
    }
}

#[gpui_kit::test]
fn a_foreground_change_checks_for_games_once_per_burst_before_the_poll(cx: &mut TestAppContext) {
    use agnoperiph::game_profiles::{AppConfig, GameProfile};

    // This test's own process stands in for the running game.
    let exe = std::env::current_exe().unwrap();
    let name = exe.file_name().unwrap().to_string_lossy().into_owned();
    let mut config = AppConfig::default();
    config.upsert_game_profile(GameProfile::new(
        "self",
        "Self",
        name,
        exe.to_string_lossy(),
    ));
    let system = Arc::new(HookedSystem::default());
    let options = AppOptions::default()
        .with_config(config)
        .with_system(system.clone())
        .with_process_watcher(true);
    let (handle, app) = open_app_with(cx, MockPeripheralService::new(), options);
    let checks = |cx: &mut TestAppContext| cx.update(|cx| app.read(cx).process_checks());
    assert_eq!(checks(cx), 0);

    system.change_foreground();
    settle(cx, handle);
    // Alt-tabbing on through other windows while the check is pending.
    for _ in 0..5 {
        system.change_foreground();
    }
    settle(cx, handle);
    assert_eq!(checks(cx), 0);
    cx.executor().advance_clock(FOREGROUND_DEBOUNCE);
    settle(cx, handle);

    assert_eq!(checks(cx), 1);
    assert_eq!(
        cx.update(|cx| app.read(cx).active_game().map(str::to_owned)),
        Some("self".to_owned())
    );

    // The poll keeps its own interval.
    cx.executor()
        .advance_clock(PROCESS_POLL_INTERVAL.saturating_sub(FOREGROUND_DEBOUNCE));
    settle(cx, handle);
    assert_eq!(checks(cx), 2);
}

#[gpui_kit::test]
fn focus_switching_follows_the_window_in_front(cx: &mut TestAppContext) {
    use agnoperiph::app::FOCUS_LEAVE_DELAY;
    use agnoperiph::game_profiles::{AppConfig, Focus, GameProfile};

    let mut config = AppConfig::default();
    let mut cs2 = GameProfile::new("cs2", "CS2", "cs2.exe", r"C:\Games\cs2.exe");
    cs2.device_targets.insert(mouse().as_str().to_owned(), 1);
    config.upsert_game_profile(cs2);
    let mut valorant = GameProfile::new(
        "valorant",
        "VALORANT",
        "VALORANT-Win64-Shipping.exe",
        r"C:\Riot Games\VALORANT-Win64-Shipping.exe",
    );
    valorant
        .device_targets
        .insert(mouse().as_str().to_owned(), 2);
    config.upsert_game_profile(valorant);
    config
        .default_targets
        .insert(mouse().as_str().to_owned(), 0);
    let system = Arc::new(RecordingSystem::new());
    let options = AppOptions::default()
        .with_config(config)
        .with_system(system.clone());
    let (handle, app) = open_app_with(cx, MockPeripheralService::new(), options);

    // The setting is off by default and lives on the Settings page.
    assert!(!cx.update(|cx| app.read(cx).config().focus_switch_enabled));
    click(cx, handle, "nav-settings");
    click(cx, handle, "pref-focus-switch");
    assert!(cx.update(|cx| app.read(cx).config().focus_switch_enabled));

    let both = HashSet::from([
        "explorer.exe".to_owned(),
        "cs2.exe".to_owned(),
        "valorant-win64-shipping.exe".to_owned(),
    ]);
    // `front` is the window's process and the ones that started it; empty for unknown.
    let show = |cx: &mut TestAppContext, running: &HashSet<String>, front: &[&str]| {
        let lineage: Vec<String> = front.iter().map(|exe| (*exe).to_owned()).collect();
        let focus = if lineage.is_empty() {
            Focus::Unknown
        } else {
            Focus::App(&lineage)
        };
        app.update(cx, |app, cx| app.handle_processes(running, focus, cx));
        settle(cx, handle);
    };
    let wait = |cx: &mut TestAppContext, delay: Duration| {
        cx.executor().advance_clock(delay);
        settle(cx, handle);
    };

    show(cx, &both, &["cs2.exe"]);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(1));
    // Alt-tabbing away keeps the game's presets for a moment, then restores Desktop / Default.
    show(cx, &both, &["explorer.exe"]);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(1));
    wait(cx, FOCUS_LEAVE_DELAY / 2);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(1));
    wait(cx, FOCUS_LEAVE_DELAY);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(0));
    assert_eq!(
        cx.update(|cx| app.read(cx).active_game_name().map(str::to_owned)),
        None
    );
    // A game coming to the front applies at once.
    show(cx, &both, &["valorant-win64-shipping.exe"]);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(2));
    // A quick look at another game switches nothing.
    show(cx, &both, &["cs2.exe"]);
    wait(cx, FOCUS_LEAVE_DELAY / 2);
    show(cx, &both, &["valorant-win64-shipping.exe"]);
    wait(cx, FOCUS_LEAVE_DELAY);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(2));
    // The window switcher, no foreground window or AgnoPeriph's own keeps what is active.
    show(cx, &both, &[]);
    wait(cx, FOCUS_LEAVE_DELAY);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(2));
    // A window that a configured game's process started counts as that game.
    show(cx, &both, &["cs2-render.exe", "cs2.exe", "steam.exe"]);
    wait(cx, FOCUS_LEAVE_DELAY);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(1));
    // A game that exits gives up its presets without the wait.
    let without_cs2 = HashSet::from([
        "explorer.exe".to_owned(),
        "valorant-win64-shipping.exe".to_owned(),
    ]);
    show(cx, &without_cs2, &["explorer.exe"]);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(0));
    // None of these switches is announced.
    assert_eq!(system.take(), Vec::<(String, String)>::new());

    // Turned off again, any running game applies, whatever is in front.
    click(cx, handle, "pref-focus-switch");
    assert!(!cx.update(|cx| app.read(cx).config().focus_switch_enabled));
    show(cx, &both, &["explorer.exe"]);
    assert_eq!(active_slot(cx, &app, &mouse()), Some(1));
}

/// Fails the write of E's actuation while `armed` is set, after the writes before it went
/// through, like a keyboard that stops answering partway through a preset switch.
struct StallsOnKeyE {
    inner: MockPeripheralService,
    armed: Arc<Mutex<bool>>,
}

impl PeripheralService for StallsOnKeyE {
    fn is_dry_run(&self) -> bool {
        self.inner.is_dry_run()
    }

    fn set_dry_run(&self, dry_run: bool) {
        self.inner.set_dry_run(dry_run);
    }

    fn refresh(&self) -> CoreResult<Vec<DeviceSnapshot>> {
        self.inner.refresh()
    }

    fn apply(
        &self,
        device: &DeviceId,
        change: SettingChange,
    ) -> Result<DeviceSnapshot, ApplyError> {
        let key_e = KeyIndex::new(KEY_E);
        // A switch writes keys that share a value as one change, so E may arrive with others.
        let before_e = match &change {
            SettingChange::Actuation {
                target: agnoperiph::backend::ActuationTarget::Key(key),
                ..
            } if *key == key_e => Some((Vec::new(), None)),
            SettingChange::ActuationMany { keys, point } if keys.contains(&key_e) => Some((
                keys.iter()
                    .copied()
                    .take_while(|&key| key != key_e)
                    .collect(),
                Some(*point),
            )),
            _ => None,
        };
        if let Some((keys, point)) = before_e
            && *self.armed.lock().unwrap()
        {
            // The keys sent before E landed.
            for key in keys {
                let point = point.expect("only a batch has keys before E");
                self.inner.apply(
                    device,
                    SettingChange::Actuation {
                        target: agnoperiph::backend::ActuationTarget::Key(key),
                        point,
                    },
                )?;
            }
            let current = self
                .inner
                .refresh()
                .ok()
                .and_then(|list| list.into_iter().find(|d| d.id() == device));
            return Err(ApplyError::failed_after_send(
                CoreError::Protocol("no matching ATK RS7 reply for cmd 0x03".to_owned()),
                current,
            ));
        }
        self.inner.apply(device, change)
    }

    fn packet_log(&self) -> Vec<PacketTraceEntry> {
        self.inner.packet_log()
    }

    fn clear_packet_log(&self) {
        self.inner.clear_packet_log();
    }
}

/// Opens the app with CS2 on keyboard preset 1, which sets Q and E to 2.00 mm and has no
/// Rapid Switch pair, and the desktop on preset 0. Returns the switch that stalls on E.
fn open_with_stalling_game_preset(
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<AgnoPeriphApp>, Arc<Mutex<bool>>) {
    use agnoperiph::game_profiles::{AppConfig, GameProfile, SavedPreset};
    use agnoperiph_core::{KeyHallEffectConfig, RapidTriggerConfig};

    let armed = Arc::new(Mutex::new(false));
    let service = StallsOnKeyE {
        inner: MockPeripheralService::new(),
        armed: armed.clone(),
    };
    service.set_dry_run(false);
    let mut config = AppConfig::default();
    let mut game_preset = SavedPreset::default();
    game_preset.has_hall_effect = true;
    game_preset.key_configs = [KEY_Q, KEY_E]
        .map(|key| {
            KeyHallEffectConfig::new(
                KeyIndex::new(key),
                travel(200),
                RapidTriggerConfig::disabled(),
            )
        })
        .to_vec();
    let profiles = config.ensure_software_profiles(&keyboard());
    profiles
        .slots
        .iter_mut()
        .find(|s| s.slot == 1)
        .unwrap()
        .saved = game_preset;
    let mut game = GameProfile::new("cs2", "CS2", "cs2.exe", r"C:\Games\cs2.exe");
    game.device_targets
        .insert(keyboard().as_str().to_owned(), 1);
    config.upsert_game_profile(game);
    config
        .default_targets
        .insert(keyboard().as_str().to_owned(), 0);
    let (handle, app) = open_app_with(cx, service, AppOptions::default().with_config(config));
    (handle, app, armed)
}

fn saved_desktop_preset(
    cx: &mut TestAppContext,
    app: &Entity<AgnoPeriphApp>,
) -> agnoperiph::game_profiles::SavedPreset {
    cx.update(|cx| {
        app.read(cx).config().software_profiles[keyboard().as_str()]
            .slots
            .iter()
            .find(|s| s.slot == 0)
            .unwrap()
            .saved
            .clone()
    })
}

fn rapid_switch_pairs(
    cx: &mut TestAppContext,
    app: &Entity<AgnoPeriphApp>,
) -> Vec<RapidSwitchPair> {
    keyboard_snapshot(cx, app)
        .hall_effect
        .unwrap()
        .snapshot
        .rapid_switch_pairs
}

fn saved_actuation(preset: &agnoperiph::game_profiles::SavedPreset, key: u16) -> u16 {
    preset
        .key_configs
        .iter()
        .find(|k| k.key == KeyIndex::new(key))
        .unwrap()
        .actuation
        .as_hundredths()
}

#[gpui_kit::test]
fn retry_after_a_failed_switch_keeps_the_desktop_preset(cx: &mut TestAppContext) {
    let (handle, app, armed) = open_with_stalling_game_preset(cx);
    assert_eq!(key_actuation(cx, &app, KEY_Q), 120);
    let desktop_pairs = rapid_switch_pairs(cx, &app);
    assert_ne!(desktop_pairs, Vec::<RapidSwitchPair>::new());

    // The game starts and the switch stops at E, after the pair was cleared and Q written.
    *armed.lock().unwrap() = true;
    let running = HashSet::from(["cs2.exe".to_owned()]);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(0));
    assert_eq!(key_actuation(cx, &app, KEY_Q), 200);
    assert_eq!(rapid_switch_pairs(cx, &app), Vec::<RapidSwitchPair>::new());

    // The automatic retry completes the switch without saving that mix as Desktop.
    *armed.lock().unwrap() = false;
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(1));
    let desktop = saved_desktop_preset(cx, &app);
    assert_eq!(saved_actuation(&desktop, KEY_Q), 120);
    assert_eq!(desktop.rapid_switch_pairs, desktop_pairs);

    // Closing the game brings Desktop back whole.
    app.update(cx, |app, cx| app.handle_running_exes(&HashSet::new(), cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(0));
    assert_eq!(key_actuation(cx, &app, KEY_Q), 120);
    assert_eq!(rapid_switch_pairs(cx, &app), desktop_pairs);
}

#[gpui_kit::test]
fn going_back_after_a_failed_switch_rewrites_the_keyboard(cx: &mut TestAppContext) {
    let (handle, app, armed) = open_with_stalling_game_preset(cx);
    let desktop_pairs = rapid_switch_pairs(cx, &app);

    *armed.lock().unwrap() = true;
    let running = HashSet::from(["cs2.exe".to_owned()]);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    assert_eq!(key_actuation(cx, &app, KEY_Q), 200);

    // Desktop is still the slot on record, but the keyboard holds part of the game preset.
    *armed.lock().unwrap() = false;
    app.update(cx, |app, cx| app.handle_running_exes(&HashSet::new(), cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &keyboard()), Some(0));
    assert_eq!(key_actuation(cx, &app, KEY_Q), 120);
    assert_eq!(rapid_switch_pairs(cx, &app), desktop_pairs);
    assert!(cx.update(|cx| !app.read(cx).config().is_switch_unconfirmed(&keyboard())));
}

// ---- Mouse presets, buttons and full profile files -------------------------------------

fn hitscan() -> DeviceId {
    DeviceId::new(MOCK_HITSCAN_ID)
}

/// Picks the item at `ix` of the open drop-down menu, counting separators.
fn pick_item(cx: &mut TestAppContext, handle: AnyWindowHandle, trigger: &'static str, ix: usize) {
    click(cx, handle, trigger);
    click(cx, handle, ix);
}

/// Position of "Disabled" in the action menu, after the clicks and the DPI actions.
const DISABLED_ITEM: usize = 8;

fn button_action(
    cx: &mut TestAppContext,
    app: &Entity<AgnoPeriphApp>,
    button: ButtonId,
) -> ButtonAction {
    let buttons = device_snapshot(cx, app, &hitscan()).buttons.unwrap();
    buttons.snapshot.action(button).unwrap()
}

fn sensor(cx: &mut TestAppContext, app: &Entity<AgnoPeriphApp>) -> PointerSnapshot {
    device_snapshot(cx, app, &hitscan())
        .pointer
        .unwrap()
        .snapshot
}

fn open_with_live_preset_mouse(
    cx: &mut TestAppContext,
    options: AppOptions,
) -> (AnyWindowHandle, Entity<AgnoPeriphApp>) {
    let service = MockPeripheralService::with_preset_mouse();
    service.set_dry_run(false);
    let opened = open_app_with(cx, service, options);
    click(cx, opened.0, device_element_id(&hitscan()));
    opened
}

#[gpui_kit::test]
fn sleep_angle_and_buttons_are_staged_then_written(cx: &mut TestAppContext) {
    let (handle, app) = open_with_live_preset_mouse(cx, AppOptions::default());
    // 10 s, 30 s, 1 min, 5 min, 10 min, never.
    pick_item(cx, handle, "sleep-timer", 5);
    click(cx, handle, "angle-inc");
    click(cx, handle, "angle-inc");
    pick_item(cx, handle, "button-action-back", DISABLED_ITEM);
    assert_eq!(
        pending_ids(cx, &app),
        vec![
            ChangeId::SleepTimeout,
            ChangeId::AngleTuning,
            ChangeId::Button(ButtonId::Back),
        ]
    );
    assert_eq!(sensor(cx, &app).sleep_timeout_s, Some(60));

    apply(cx, handle);
    let state = sensor(cx, &app);
    assert_eq!(
        (state.sleep_timeout_s, state.angle_tuning_deg),
        (Some(0), Some(2))
    );
    assert_eq!(
        button_action(cx, &app, ButtonId::Back),
        ButtonAction::Disabled
    );

    click(cx, handle, "default-buttons");
    apply(cx, handle);
    assert_eq!(
        button_action(cx, &app, ButtonId::Back),
        ButtonId::Back.default_action()
    );
}

#[gpui_kit::test]
fn a_button_can_send_a_key_with_modifiers(cx: &mut TestAppContext) {
    let (handle, app) = open_with_live_preset_mouse(cx, AppOptions::default());
    // A profile file is the short way to a key binding; the menu needs hover for submenus.
    let key = |modifiers| ButtonAction::Key {
        modifiers,
        usage: 0x04,
    };
    let mut profile = agnoperiph_core::ExportedProfile::new("Keys");
    profile.buttons = Some(ButtonSnapshot::new(vec![ButtonBinding::new(
        ButtonId::Forward,
        key(0),
    )]));
    app.update(cx, |app, cx| app.import_profile(profile, cx));
    settle(cx, handle);
    click(cx, handle, "button-modifier-forward-ctrl");
    click(cx, handle, "button-modifier-forward-shift");
    apply(cx, handle);
    assert_eq!(button_action(cx, &app, ButtonId::Forward), key(0x03));
}

#[gpui_kit::test]
fn a_mouse_without_onboard_profiles_switches_presets(cx: &mut TestAppContext) {
    let (handle, app) = open_with_live_preset_mouse(cx, AppOptions::default());
    assert_eq!(active_slot(cx, &app, &hitscan()), Some(0));
    let default = sensor(cx, &app);

    // An unused preset starts as a copy of what the mouse has.
    click(cx, handle, ("preset", 1u64));
    assert_eq!(sensor(cx, &app), default);
    click(cx, handle, ("dpi-inc", 0u64));
    click(cx, handle, ("polling-rate", 4000u64));
    pick_item(cx, handle, "button-action-back", DISABLED_ITEM);
    apply(cx, handle);
    click(cx, handle, ("dpi-active", 2u64));
    let game = sensor(cx, &app);
    assert_ne!(game, default);

    click(cx, handle, ("preset", 0u64));
    assert_eq!(active_slot(cx, &app, &hitscan()), Some(0));
    assert_eq!(sensor(cx, &app), default);
    assert_eq!(
        button_action(cx, &app, ButtonId::Back),
        ButtonId::Back.default_action()
    );
    click(cx, handle, ("preset", 1u64));
    assert_eq!(sensor(cx, &app), game);
    assert_eq!(
        button_action(cx, &app, ButtonId::Back),
        ButtonAction::Disabled
    );
}

#[gpui_kit::test]
fn a_dpi_stage_picked_on_the_mouse_stays_with_its_preset(cx: &mut TestAppContext) {
    let service = Arc::new(MockPeripheralService::with_preset_mouse());
    service.set_dry_run(false);
    let (handle, app) = open_shared_app(cx, service.clone(), AppOptions::default());
    click(cx, handle, device_element_id(&hitscan()));
    service.simulate_hardware_change(&hitscan(), |stored| {
        stored.pointer.as_mut().unwrap().snapshot.active_dpi_stage = 2;
    });
    click(cx, handle, ("preset", 1u64));
    click(cx, handle, ("dpi-active", 0u64));
    click(cx, handle, ("preset", 0u64));
    assert_eq!(sensor(cx, &app).active_dpi_stage, 2);
}

#[gpui_kit::test]
fn a_game_switches_the_mouse_preset(cx: &mut TestAppContext) {
    use agnoperiph::game_profiles::{AppConfig, GameProfile};

    let mut config = AppConfig::default();
    let mut game = GameProfile::new("cs2", "CS2", "cs2.exe", r"C:\Games\cs2.exe");
    game.device_targets.insert(hitscan().as_str().to_owned(), 1);
    config.upsert_game_profile(game);
    config
        .default_targets
        .insert(hitscan().as_str().to_owned(), 0);
    let (handle, app) = open_with_live_preset_mouse(cx, AppOptions::default().with_config(config));
    click(cx, handle, ("preset", 1u64));
    click(cx, handle, ("dpi-inc", 0u64));
    apply(cx, handle);
    let tuned = sensor(cx, &app);
    click(cx, handle, ("preset", 0u64));
    assert_ne!(sensor(cx, &app), tuned);

    let running = HashSet::from(["cs2.exe".to_owned()]);
    app.update(cx, |app, cx| app.handle_running_exes(&running, cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &hitscan()), Some(1));
    assert_eq!(sensor(cx, &app), tuned);
    app.update(cx, |app, cx| app.handle_running_exes(&HashSet::new(), cx));
    settle(cx, handle);
    assert_eq!(active_slot(cx, &app, &hitscan()), Some(0));
}

#[gpui_kit::test]
fn a_profile_file_restores_paired_keys_bindings_and_macros(cx: &mut TestAppContext) {
    let service = MockPeripheralService::new();
    service.set_dry_run(false);
    let (handle, app) = open_app(cx, service);
    click(cx, handle, device_element_id(&keyboard()));
    let original = keyboard_snapshot(cx, &app);
    let (_, json) = cx
        .update(|cx| app.read(cx).export_profile_json())
        .expect("keyboard exports");

    // A file from the same keyboard without any of those parts clears them.
    let mut empty: agnoperiph_core::ExportedProfile = serde_json::from_str(&json).unwrap();
    let he = empty.hall_effect.as_mut().unwrap();
    he.socd_pairs.clear();
    he.rapid_switch_pairs.clear();
    he.dks_bindings.clear();
    he.dks_keys.clear();
    he.mod_tap_bindings.clear();
    he.toggle_bindings.clear();
    empty.keymap.as_mut().unwrap().layers[1][usize::from(KEY_Q)] = KeyCode::new(0, 0x05);
    for slot in empty.macros.as_mut().unwrap() {
        slot.steps.clear();
    }
    app.update(cx, |app, cx| app.import_profile(empty, cx));
    settle(cx, handle);
    let ids = pending_ids(cx, &app);
    assert_eq!(
        ids,
        vec![ChangeId::KeyFunctions, ChangeId::Keymap, ChangeId::Macros]
    );
    apply(cx, handle);
    assert_eq!(pending_ids(cx, &app), Vec::<ChangeId>::new());
    let cleared = keyboard_snapshot(cx, &app);
    let functions = cleared.hall_effect.as_ref().unwrap();
    assert_eq!(functions.snapshot.socd_pairs, []);
    assert_eq!(functions.snapshot.dks_bindings, []);

    let profile = serde_json::from_str(&json).unwrap();
    app.update(cx, |app, cx| app.import_profile(profile, cx));
    settle(cx, handle);
    apply(cx, handle);
    let restored = keyboard_snapshot(cx, &app);
    assert_eq!(restored.hall_effect, original.hall_effect);
    assert_eq!(restored.keymap, original.keymap);
    assert_eq!(restored.macros, original.macros);
}

#[gpui_kit::test]
fn reporting_a_device_copies_the_report_and_opens_github(cx: &mut TestAppContext) {
    let system = Arc::new(RecordingSystem::new());
    let options = AppOptions::default().with_system(system.clone());
    let (handle, app) = open_with_live_preset_mouse(cx, options);
    let open = |cx: &mut TestAppContext| {
        // Import, export, separator, copy diagnostics, report.
        pick_item(cx, handle, "profile-file-menu", 4);
    };
    open(cx);
    assert!(exists(cx, handle, "report-confirm"));
    assert_eq!(system.take_opened(), [""; 0]);
    click(cx, handle, "report-cancel");
    assert_eq!(system.take_opened(), [""; 0]);

    open(cx);
    click(cx, handle, "report-confirm");
    // The address carries nothing about the user or the device.
    assert_eq!(
        system.take_opened(),
        vec!["https://github.com/D9theCoder/AgnoPeriph/issues/new/choose".to_owned()]
    );
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    let report = copied.expect("the report is on the clipboard");
    assert!(report.contains("- Buttons: right=Right click"));
    assert_eq!(report, cx.update(|cx| app.read(cx).diagnostic_report()));
}
