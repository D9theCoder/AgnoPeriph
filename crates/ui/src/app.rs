//! Root window view: owns device state, selection, dry-run mode, the write queue,
//! persistent configuration and the automatic Game Profile switcher.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use agnoperiph_core::{
    BatteryStatus, ConnectionKind, CoreError, CoreResult, DeviceId, KeyIndex, ProfileSlot,
    TravelHundredthsMm,
};
use agnoperiph_transport::{PacketOutcome, PacketTraceEntry};
use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, Selectable, Sizable, Theme, ThemeMode, TitleBar,
    WindowExt,
    alert::Alert,
    button::{Button, ButtonVariant, ButtonVariants},
    h_flex,
    input::InputEvent,
    spinner::Spinner,
    tab::{Tab, TabBar},
    tag::Tag,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::backend::{
    ApplyError, DeviceSnapshot, PeripheralService, SettingChange, UnavailableDevice,
};
use crate::battery_alerts::BatteryAlertTracker;
use crate::controls::{Controls, InputRole, SliderRange, SliderRole};
use crate::design::{Accent, DISPLAY_FONT, dp};
use crate::device_watch::DeviceWatch;
use crate::dirty_bar::ParkedDraft;
use crate::draft::{ChangeId, DeviceDraft, DraftHistory};
use crate::game_profiles::{
    ActiveProcessWatcher, AppConfig, ConfigLoadError, DetectedGame, DeviceSoftwareProfiles, Focus,
};
use crate::key_tester::{KeyTesterView, TesterUi};
use crate::smooth_scroll::{ScrollIds, SmoothScroll};
use crate::system::{DetachedSystem, SystemIntegration};
use crate::timing::{Span, TimingLog};
use crate::tray_model::TrayChanged;
use crate::updates::{GithubReleases, ReleaseSource, UpdateUi};
use crate::widgets::{
    MarkedSwitch, battery_glyph, battery_label, block, chip, connection_icon, page_title,
};
use crate::{
    calibration, game_profiles_view, hall_effect_panel, inspector_drawer, keyboard_config_panel,
    keymap_panel, macro_panel, pointer_panel, profile_bar, rgb_panel, settings_view, sidebar,
};

/// How often the process watcher looks for configured games.
pub const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(1500);
/// How long a foreground change waits before the process check it asks for, so that a burst
/// such as alt-tabbing through windows is checked once. Kept short: it adds to every switch
/// that follows a window change.
pub const FOREGROUND_DEBOUNCE: Duration = Duration::from_millis(50);
/// With focus-based switching, how long another window has to stay in front before a game
/// that is still running gives up its presets, so a quick look elsewhere switches nothing.
pub const FOCUS_LEAVE_DELAY: Duration = Duration::from_millis(250);
/// How often wired peripherals are checked for direct onboard edits (e.g. `Fn + RGB`, Win Lock).
pub const HARDWARE_SYNC_INTERVAL: Duration = Duration::from_secs(2);
/// How long a device's full read after a profile switch waits for the device to be left
/// alone. The read takes over a hundred round trips on an ATK RS7, and a switch back (an
/// alt-tab and return) queued behind it would wait for all of them.
pub const READ_BACK_SETTLE: Duration = Duration::from_secs(3);
/// The wait before asking again for a full read that couldn't run yet.
pub const LOAD_RETRY_INTERVAL: Duration = Duration::from_millis(250);

/// Notice shown above the workspace after a failed operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Banner {
    title: SharedString,
    message: SharedString,
}

impl Banner {
    pub fn title(&self) -> &SharedString {
        &self.title
    }

    pub fn message(&self) -> &SharedString {
        &self.message
    }
}

/// What a re-enumeration reports back from the background.
struct RefreshReply {
    devices: CoreResult<Vec<DeviceSnapshot>>,
    unavailable: Vec<UnavailableDevice>,
    dry_run: bool,
}

impl RefreshReply {
    fn read(service: &dyn PeripheralService, found: &mut dyn FnMut(&DeviceSnapshot)) -> Self {
        // The unavailable list is only current once `identify` has returned.
        let devices = service.identify(found);
        Self {
            devices,
            unavailable: service.unavailable_devices(),
            dry_run: service.is_dry_run(),
        }
    }
}

/// Which panel-local edits a write commits, so a successful write clears only those.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DraftScope {
    Macros,
    None,
}

impl DraftScope {
    fn of(change: &SettingChange) -> Self {
        match change {
            SettingChange::Macros(_) => Self::Macros,
            _ => Self::None,
        }
    }
}

/// What runs once the pending edits have been applied, from the unsaved-changes guard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AfterApply {
    SwitchProfile { device: DeviceId, slot: u8 },
}

/// Why a queued write exists, which decides what happens after it lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JobOrigin {
    /// A user edit; clears the matching draft on success.
    User(DraftScope),
    /// Commits the unsaved edits. `steps[i]` names the change written by step `i`.
    ApplyDraft { steps: Vec<ChangeId> },
    /// Activates a profile slot, from the profile bar or the Game Profile switcher.
    ProfileSwitch {
        slot: u8,
        is_software: bool,
        is_automatic: bool,
        /// When the process check that asked for an automatic switch saw the game change.
        detected: Option<Instant>,
    },
    /// The full read a profile switch left out. It writes nothing, but holds its device like
    /// a write so that nothing acts on the unconfirmed values.
    ReadBack,
    /// Starts a calibration run; marks calibration active only once the write succeeds.
    CalibrationStart,
    /// Periodic calibration progress read; never marks the window busy.
    CalibrationPoll,
}

impl JobOrigin {
    fn is_background(&self) -> bool {
        matches!(self, Self::CalibrationPoll)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct WriteJob {
    pub(crate) device: DeviceId,
    pub(crate) changes: Vec<SettingChange>,
    pub(crate) origin: JobOrigin,
}

/// Why the process watcher looks again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchSignal {
    Poll,
    Foreground,
}

/// Batches per-device automatic preset switches from one game launch/exit into one notification.
#[derive(Debug, Clone)]
pub(crate) struct PendingSwitchNotice {
    game_name: Option<String>,
    applied: Vec<(String, String)>,
}

/// A change away from a running game that waits for [`FOCUS_LEAVE_DELAY`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct FocusLeave {
    /// The game to change to, or `None` for the desktop presets.
    target: Option<String>,
    /// When another window was first seen in front, on the executor's clock.
    since: Instant,
}

/// Times one game change, from detection until every automatic switch has settled.
#[derive(Debug)]
struct SwitchTiming {
    span: Span<'static>,
    writes: usize,
    failed: usize,
}

/// Times a refresh until its first device and until every device has been read.
#[derive(Debug, Default)]
struct LoadTiming {
    first_device: Option<Span<'static>>,
    full_snapshot: Option<Span<'static>>,
}

impl LoadTiming {
    fn start(log: &TimingLog, dry_run: bool) -> Self {
        let span = |op| {
            let mut span = log.span(op);
            span.field("dry_run", &dry_run);
            Some(span)
        };
        Self {
            first_device: span("first_device"),
            full_snapshot: span("full_snapshot"),
        }
    }

    fn cancel(&mut self) {
        // A dropped span is written, so an abandoned one has to be cancelled.
        for span in [self.first_device.take(), self.full_snapshot.take()]
            .into_iter()
            .flatten()
        {
            span.cancel();
        }
    }
}

/// Top-level destination shown in the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Device,
    GameProfiles,
    Settings,
}

/// Sub-view of a device's workspace. Which ones appear follows its capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardTab {
    Sensor,
    Triggers,
    Keybinds,
    Lighting,
    Macros,
    Advanced,
}

impl KeyboardTab {
    pub const ALL: [Self; 6] = [
        Self::Sensor,
        Self::Triggers,
        Self::Keybinds,
        Self::Lighting,
        Self::Macros,
        Self::Advanced,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Sensor => "Sensor",
            Self::Triggers => "Triggers & paired keys",
            Self::Keybinds => "Keybinds",
            Self::Lighting => "Lighting",
            Self::Macros => "Macros",
            Self::Advanced => "Advanced",
        }
    }
}

type GameDiscovery = Arc<dyn Fn() -> Vec<DetectedGame> + Send + Sync>;

/// Construction options for [`AgnoPeriphApp`].
///
/// The default is fully detached from the host: no config file, no registry access,
/// no process polling and an empty game scan. The binary opts in with [`Self::live`].
#[non_exhaustive]
pub struct AppOptions {
    system: Arc<dyn SystemIntegration>,
    config: AppConfig,
    config_error: Option<ConfigLoadError>,
    discover_games: GameDiscovery,
    watch_processes: bool,
    watch_hardware: bool,
    show_dev_tools: bool,
    check_updates: bool,
    releases: Arc<dyn ReleaseSource>,
    timing: TimingLog,
}

impl std::fmt::Debug for AppOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppOptions")
            .field("watch_processes", &self.watch_processes)
            .field("watch_hardware", &self.watch_hardware)
            .field("show_dev_tools", &self.show_dev_tools)
            .field("check_updates", &self.check_updates)
            .finish_non_exhaustive()
    }
}

impl Default for AppOptions {
    fn default() -> Self {
        Self {
            system: Arc::new(DetachedSystem),
            config: AppConfig::default(),
            config_error: None,
            discover_games: Arc::new(Vec::new),
            watch_processes: false,
            watch_hardware: false,
            show_dev_tools: true,
            check_updates: false,
            releases: Arc::new(GithubReleases::default()),
            timing: TimingLog::default(),
        }
    }
}

#[derive(Default)]
struct ConfigSave {
    pending: Option<AppConfig>,
    worker_running: bool,
}

impl AppOptions {
    /// Options for the real desktop app: config on disk, installed game scan, process watcher.
    pub fn live(system: Arc<dyn SystemIntegration>, config: AppConfig) -> Self {
        Self {
            system,
            config,
            config_error: None,
            discover_games: Arc::new(crate::game_profiles::discover_installed_games),
            watch_processes: true,
            watch_hardware: true,
            show_dev_tools: cfg!(debug_assertions),
            check_updates: true,
            releases: Arc::new(GithubReleases::default()),
            timing: TimingLog::default(),
        }
    }

    /// Records how long automatic Game Profile switches take.
    pub fn with_timing_log(mut self, log: TimingLog) -> Self {
        self.timing = log;
        self
    }

    pub fn with_dev_tools(mut self, enabled: bool) -> Self {
        self.show_dev_tools = enabled;
        self
    }

    pub fn with_system(mut self, system: Arc<dyn SystemIntegration>) -> Self {
        self.system = system;
        self
    }

    pub fn with_config(mut self, config: AppConfig) -> Self {
        self.config = config;
        self
    }

    /// Reports that the saved configuration couldn't be loaded. The app shows a notice and
    /// saves nothing until the user replaces the file from it.
    pub fn with_config_error(mut self, error: Option<ConfigLoadError>) -> Self {
        self.config_error = error;
        self
    }

    pub fn with_game_discovery(
        mut self,
        discover: impl Fn() -> Vec<DetectedGame> + Send + Sync + 'static,
    ) -> Self {
        self.discover_games = Arc::new(discover);
        self
    }

    pub fn with_process_watcher(mut self, enabled: bool) -> Self {
        self.watch_processes = enabled;
        self
    }

    pub fn with_hardware_watcher(mut self, enabled: bool) -> Self {
        self.watch_hardware = enabled;
        self
    }

    /// Whether the app checks for a newer release when it starts.
    pub fn with_update_check(mut self, enabled: bool) -> Self {
        self.check_updates = enabled;
        self
    }

    /// Replaces the release source, for tests and previews.
    pub fn with_release_source(mut self, source: Arc<dyn ReleaseSource>) -> Self {
        self.releases = source;
        self
    }
}

/// The oldest queued job whose device has been read and has no write in flight.
fn next_startable(
    queue: &VecDeque<WriteJob>,
    in_flight: &BTreeMap<DeviceId, JobOrigin>,
    is_loading: impl Fn(&DeviceId) -> bool,
) -> Option<usize> {
    queue
        .iter()
        .position(|job| !in_flight.contains_key(&job.device) && !is_loading(&job.device))
}

/// The AgnoPeriph main window.
///
/// Owns the loaded device snapshots and all view state. Every service call runs on the
/// background executor; replies to superseded refreshes are dropped by revision. A refresh
/// lists the devices as soon as they are identified, then reads them in parallel; one that
/// is still loading takes no writes. Writes are queued so automatic switches never drop:
/// each device runs its own jobs one at a time and in order, without waiting for other
/// devices.
pub struct AgnoPeriphApp {
    pub(crate) service: Arc<dyn PeripheralService>,
    pub(crate) system: Arc<dyn SystemIntegration>,
    pub(crate) discover_games: GameDiscovery,
    devices: Vec<DeviceSnapshot>,
    pub(crate) selected: Option<DeviceId>,
    route: Route,
    /// Incremented by every refresh; a reply carrying an older revision is stale.
    revision: u64,
    has_loaded: bool,
    is_loading: bool,
    queue: VecDeque<WriteJob>,
    /// Origin of each device's write in flight. A write is never cancelled, because a
    /// superseded one has still reached the device.
    in_flight: BTreeMap<DeviceId, JobOrigin>,
    /// Writes started per device, so a read begun before one is not shown over it.
    write_counts: BTreeMap<DeviceId, u64>,
    dry_run: bool,
    show_dev_tools: bool,
    is_inspector_open: bool,
    reconnect_attempts: u8,
    banner: Option<Banner>,
    /// The device whose failed write the banner reports; another's success keeps it.
    banner_device: Option<DeviceId>,
    pub(crate) releases: Arc<dyn ReleaseSource>,
    pub(crate) updates: UpdateUi,
    packets: Vec<PacketTraceEntry>,
    formatted_packets: Arc<Vec<inspector_drawer::FormattedPacket>>,
    suppressed_packets: usize,
    pub(crate) selected_key: KeyIndex,
    pub(crate) selected_keys: BTreeSet<KeyIndex>,
    /// Unsaved edits of the other devices, each kept until its device is shown again.
    pub(crate) parked: HashMap<DeviceId, ParkedDraft>,
    /// Unsaved edits for `draft_device`, shown in the dirty bar until applied or discarded.
    pub(crate) draft: DeviceDraft,
    pub(crate) draft_device: Option<DeviceId>,
    pub(crate) history: DraftHistory,
    /// Selected device with the draft applied; `None` when nothing is staged.
    pub(crate) effective: Option<DeviceSnapshot>,
    /// Last discarded draft, restorable from the Discard notification.
    pub(crate) discarded: Option<(DeviceId, DeviceDraft)>,
    /// Why the last Apply stopped early; the dirty bar offers Retry.
    pub(crate) apply_failure: Option<SharedString>,
    pub(crate) after_apply: BTreeMap<DeviceId, AfterApply>,
    pub(crate) is_changes_open: bool,
    pub(crate) is_shortcuts_open: bool,
    pub(crate) tester: TesterUi,
    pub(crate) tester_view: Entity<KeyTesterView>,
    pub(crate) battery_alerts: BatteryAlertTracker,
    pub(crate) watch: DeviceWatch,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) keyboard_tab: KeyboardTab,
    pub(crate) paired: hall_effect_panel::PairedKeysUi,
    pub(crate) keymap_ui: keymap_panel::KeymapUi,
    pub(crate) lighting: rgb_panel::LightingUi,
    pub(crate) macros_ui: macro_panel::MacroUi,
    pub(crate) games_ui: game_profiles_view::GamesUi,
    pub(crate) config: AppConfig,
    /// Set while the file on disk couldn't be loaded; nothing is saved over it.
    pub(crate) config_error: Option<ConfigLoadError>,
    pub(crate) active_game: Option<String>,
    /// Profile slot last confirmed active per device by the Game Profile switcher.
    pub(crate) applied_targets: BTreeMap<String, u8>,
    /// Transient retry count per `(device_id, target_slot)` for the active automatic switch.
    pub(crate) auto_switch_retries: BTreeMap<(String, u8), u8>,
    /// Devices with an automatic switch queued or in flight.
    pending_targets: BTreeSet<String>,
    /// Coalesced Windows notification waiting for all queued switches of one game change to settle.
    pub(crate) pending_switch_notice: Option<PendingSwitchNotice>,
    pub(crate) auto_switch_note: Option<SharedString>,
    /// With focus-based switching, the change away from the active game waiting to happen.
    focus_leave: Option<FocusLeave>,
    timing: TimingLog,
    switch_timing: Option<SwitchTiming>,
    /// When the last game change was detected.
    game_detected: Option<Instant>,
    /// The detection each device's last logged switch answered.
    switch_logged: BTreeMap<DeviceId, Instant>,
    /// When each device's last profile switch finished, by the executor's clock; its
    /// read-back waits [`READ_BACK_SETTLE`] after it.
    switch_settled: BTreeMap<DeviceId, Instant>,
    process_checks: usize,
    load_timing: LoadTiming,
    pub(crate) calibration: calibration::CalibrationUi,
    pub(crate) controls: Option<Controls>,
    pub(crate) window_handle: Option<AnyWindowHandle>,
    pub(crate) smooth_scroll: SmoothScroll,
    config_save: Arc<Mutex<ConfigSave>>,
    syncing_hardware: bool,
    watcher: Option<Task<()>>,
    hardware_watcher: Option<Task<()>>,
    device_watcher: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    control_subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for AgnoPeriphApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgnoPeriphApp")
            .field("devices", &self.devices.len())
            .field("selected", &self.selected)
            .field("dry_run", &self.dry_run)
            .field("in_flight", &self.in_flight)
            .finish_non_exhaustive()
    }
}

impl AgnoPeriphApp {
    /// Creates the view with detached options. Call [`Self::attach_window`] before rendering.
    pub fn new(service: Arc<dyn PeripheralService>, cx: &mut Context<Self>) -> Self {
        Self::with_options(service, AppOptions::default(), cx)
    }

    /// Creates the view and starts the initial device scan.
    pub fn with_options(
        service: Arc<dyn PeripheralService>,
        options: AppOptions,
        cx: &mut Context<Self>,
    ) -> Self {
        let dry_run = service.is_dry_run();
        let check_updates = options.check_updates;
        crate::shortcuts::bind_keys(cx);
        crate::design::apply(options.config.theme_mode, options.config.accent, cx);
        let theme_subscription = cx.observe_global::<Theme>(|_, cx| cx.notify());
        let app_entity = cx.entity();
        let tester_view = cx.new(|cx| KeyTesterView::new(&app_entity, cx));
        let mut app = Self {
            service,
            system: options.system,
            discover_games: options.discover_games,
            devices: Vec::new(),
            selected: None,
            route: Route::Device,
            revision: 0,
            has_loaded: false,
            is_loading: false,
            queue: VecDeque::new(),
            in_flight: BTreeMap::new(),
            write_counts: BTreeMap::new(),
            dry_run,
            show_dev_tools: options.show_dev_tools,
            is_inspector_open: options.show_dev_tools,
            reconnect_attempts: 0,
            banner: None,
            banner_device: None,
            releases: options.releases,
            updates: UpdateUi::default(),
            packets: Vec::new(),
            formatted_packets: Arc::new(Vec::new()),
            suppressed_packets: 0,
            selected_key: KeyIndex::new(0),
            selected_keys: BTreeSet::new(),
            draft: DeviceDraft::default(),
            draft_device: None,
            parked: HashMap::new(),
            history: DraftHistory::default(),
            effective: None,
            discarded: None,
            apply_failure: None,
            after_apply: BTreeMap::new(),
            is_changes_open: false,
            is_shortcuts_open: false,
            tester: TesterUi::default(),
            tester_view,
            battery_alerts: BatteryAlertTracker::default(),
            watch: DeviceWatch::default(),
            focus_handle: cx.focus_handle(),
            keyboard_tab: KeyboardTab::Triggers,
            paired: hall_effect_panel::PairedKeysUi::default(),
            keymap_ui: keymap_panel::KeymapUi::default(),
            lighting: rgb_panel::LightingUi::default(),
            macros_ui: macro_panel::MacroUi::default(),
            games_ui: game_profiles_view::GamesUi::default(),
            config: options.config,
            config_error: options.config_error,
            active_game: None,
            applied_targets: BTreeMap::new(),
            auto_switch_retries: BTreeMap::new(),
            pending_targets: BTreeSet::new(),
            pending_switch_notice: None,
            auto_switch_note: None,
            focus_leave: None,
            timing: options.timing,
            switch_timing: None,
            game_detected: None,
            switch_logged: BTreeMap::new(),
            switch_settled: BTreeMap::new(),
            process_checks: 0,
            load_timing: LoadTiming::default(),
            calibration: calibration::CalibrationUi::default(),
            controls: None,
            window_handle: None,
            smooth_scroll: SmoothScroll::default(),
            config_save: Arc::default(),
            syncing_hardware: false,
            watcher: None,
            hardware_watcher: None,
            device_watcher: None,
            _subscriptions: vec![theme_subscription],
            control_subscriptions: Vec::new(),
        };
        if options.watch_processes {
            app.watcher = Some(Self::spawn_process_watcher(&app.system, cx));
        }
        if options.watch_hardware {
            app.hardware_watcher = Some(Self::spawn_hardware_watcher(cx));
            app.device_watcher = Some(Self::spawn_device_watcher(cx));
        }
        app.refresh(cx);
        if check_updates {
            app.check_for_updates(false, cx);
        }
        app
    }

    /// Creates the app entity for `window` in one step, as `open_window` expects.
    pub fn build(
        service: Arc<dyn PeripheralService>,
        options: AppOptions,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let app = cx.new(|cx| Self::with_options(service, options, cx));
        app.update(cx, |app, cx| app.attach_window(window, cx));
        app
    }

    /// Binds the app to a (new) window: rebuilds window-bound controls and syncs them.
    ///
    /// The app outlives its window when it runs in the notification area, so this is
    /// called again whenever the window is reopened.
    pub fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::design::init_fonts(cx);
        self.window_handle = Some(window.window_handle());
        self.sync_packets();
        self.rebuild_controls(window, cx);
        self.sync_controls(window, cx);
        self.focus_handle.focus(window, cx);
        self.watch_window_visibility(window, cx);
        self.tester.clear_error();
        self.update_live_polling(cx);
        // Nothing synced while there was no window; catch up on `Fn` edits.
        self.sync_hardware_now(cx);
        cx.notify();
    }

    /// Called when the window closes but the app keeps running in the notification area.
    pub fn detach_window(&mut self, cx: &mut Context<Self>) {
        self.window_handle = None;
        self.control_subscriptions.clear();
        self.controls = None;
        self.smooth_scroll.detach();
        self.sync_packets();
        self.is_changes_open = false;
        self.is_shortcuts_open = false;
        self.tester.clear_error();
        self.update_live_polling(cx);
    }

    pub(crate) fn has_window(&self) -> bool {
        self.window_handle.is_some()
    }

    fn device_ranges(&self) -> (SliderRange, SliderRange, f32) {
        let (travel, rt) = self
            .selected_device()
            .and_then(|d| d.hall_effect.as_ref())
            .map_or(
                (
                    SliderRange::new(10u16, 340u16, 2u16),
                    SliderRange::new(2u16, 340u16, 2u16),
                ),
                |he| {
                    let caps = &he.capabilities;
                    let travel = SliderRange::travel(
                        caps.actuation_min,
                        caps.actuation_max,
                        caps.actuation_step,
                    );
                    let rt = match (caps.rapid_trigger_min, caps.rapid_trigger_max) {
                        (Some(min), Some(max)) => {
                            SliderRange::travel(min, max, caps.actuation_step)
                        }
                        _ => travel,
                    };
                    (travel, rt)
                },
            );
        let speed = f32::from(
            self.selected_device()
                .and_then(|d| d.rgb.as_ref())
                .and_then(|rgb| {
                    rgb.capabilities
                        .zones
                        .iter()
                        .find(|z| z.id == self.lighting.zone)
                        .map(|z| z.max_speed)
                })
                .unwrap_or(255),
        );
        (travel, rt, speed)
    }

    fn rebuild_controls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (travel, rt, speed) = self.device_ranges();
        let (controls, subscriptions) = Controls::new(travel, rt, speed, window, cx);
        self.controls = Some(controls);
        self.control_subscriptions = subscriptions;
    }

    /// Pushes the current model values into sliders and inputs.
    pub(crate) fn sync_controls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (travel, rt, speed) = self.device_ranges();
        let needs_rebuild = self.controls.as_ref().is_some_and(|c| {
            c.travel_range != travel
                || c.rt_range != rt
                || (c.speed_max - speed).abs() > f32::EPSILON
        });
        if needs_rebuild {
            self.rebuild_controls(window, cx);
        }
        hall_effect_panel::sync_controls(self, window, cx);
        rgb_panel::sync_controls(self, window, cx);
    }

    /// Schedules [`Self::sync_controls`] once the current update finishes.
    pub(crate) fn request_sync(&self, cx: &mut Context<Self>) {
        let Some(handle) = self.window_handle else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let _ = cx.update_window(handle, |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.sync_controls(window, cx));
            });
        })
        .detach();
    }

    pub fn devices(&self) -> &[DeviceSnapshot] {
        &self.devices
    }

    pub fn device(&self, id: &DeviceId) -> Option<&DeviceSnapshot> {
        self.devices.iter().find(|device| device.id() == id)
    }

    pub fn selected_device_id(&self) -> Option<&DeviceId> {
        self.selected.as_ref()
    }

    /// The selected device as the editors show it: device values with unsaved edits applied.
    pub fn selected_device(&self) -> Option<&DeviceSnapshot> {
        let id = self.selected.as_ref()?;
        match &self.effective {
            Some(effective) if effective.id() == id => Some(effective),
            _ => self.device(id),
        }
    }

    /// The selected device's values as last read from (or written to) the device.
    pub(crate) fn selected_raw(&self) -> Option<&DeviceSnapshot> {
        self.device(self.selected.as_ref()?)
    }

    pub fn route(&self) -> Route {
        self.route
    }

    /// The tab on screen: the chosen one if the selected device offers it, else its first.
    pub fn keyboard_tab(&self) -> KeyboardTab {
        let tabs = self.keyboard_tabs();
        if tabs.contains(&self.keyboard_tab) {
            self.keyboard_tab
        } else {
            tabs.first().copied().unwrap_or(self.keyboard_tab)
        }
    }

    /// Whether a calibration run is active on the selected keyboard.
    pub fn is_calibrating(&self) -> bool {
        self.calibration.is_active
    }

    /// Calibration progress reads completed since the current run started.
    pub fn calibration_polls(&self) -> usize {
        self.calibration.polls
    }

    pub fn selected_key(&self) -> KeyIndex {
        self.selected_key
    }

    pub fn selected_keys(&self) -> &BTreeSet<KeyIndex> {
        &self.selected_keys
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// Id of the Game Profile whose executable is running, if auto switching matched one.
    pub fn active_game(&self) -> Option<&str> {
        self.active_game.as_deref()
    }

    /// Display name of the active Game Profile, or `None` on the desktop default.
    pub fn active_game_name(&self) -> Option<&str> {
        let id = self.active_game.as_deref()?;
        self.config.game_profile(id).map(|p| p.name.as_str())
    }

    /// Explains a part of a Game Profile switch that wasn't written automatically.
    pub fn auto_switch_note(&self) -> Option<&SharedString> {
        self.auto_switch_note.as_ref()
    }

    /// How many times the process watcher has looked for games.
    pub fn process_checks(&self) -> usize {
        self.process_checks
    }

    pub fn is_dry_run(&self) -> bool {
        self.dry_run
    }

    /// Whether a refresh is still identifying devices. Their full reads follow, see
    /// [`Self::is_device_loading`].
    pub fn is_loading(&self) -> bool {
        self.is_loading
    }

    /// Whether `device` is listed but its full read hasn't finished.
    pub fn is_device_loading(&self, device: &DeviceId) -> bool {
        self.device(device).is_some_and(|d| d.is_loading)
    }

    pub fn has_loading_devices(&self) -> bool {
        self.devices.iter().any(|d| d.is_loading)
    }

    pub(crate) fn is_selected_loading(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|device| self.is_device_loading(device))
    }

    /// `true` while a user-visible write to the selected device is in flight; background
    /// polls don't count.
    pub fn is_busy(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|device| self.is_busy_for(device))
    }

    pub fn is_busy_for(&self, device: &DeviceId) -> bool {
        self.in_flight
            .get(device)
            .is_some_and(|o| !o.is_background())
    }

    pub fn is_write_in_flight(&self, device: &DeviceId) -> bool {
        self.in_flight.contains_key(device)
    }

    /// Whether any device has a write queued or in flight.
    pub fn has_pending_writes(&self) -> bool {
        !self.in_flight.is_empty() || !self.queue.is_empty()
    }

    pub fn has_pending_writes_for(&self, device: &DeviceId) -> bool {
        self.is_write_in_flight(device) || self.queue.iter().any(|job| job.device == *device)
    }

    /// [`Self::has_pending_writes_for`] the selected device.
    pub(crate) fn has_pending_writes_here(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|device| self.has_pending_writes_for(device))
    }

    pub fn is_inspector_open(&self) -> bool {
        self.is_inspector_open
    }

    pub fn banner(&self) -> Option<&Banner> {
        self.banner.as_ref()
    }

    /// The frames the inspector shows; empty while it is not on screen.
    pub fn packets(&self) -> &[PacketTraceEntry] {
        &self.packets
    }

    /// The whole trace, read from the service for a report the user asked for.
    pub(crate) fn recorded_packets(&self) -> Vec<PacketTraceEntry> {
        self.service.packet_log()
    }

    pub(crate) fn formatted_packets(&self) -> &Arc<Vec<inspector_drawer::FormattedPacket>> {
        &self.formatted_packets
    }

    pub(crate) fn suppressed_packets(&self) -> usize {
        self.suppressed_packets
    }

    /// Re-enumerates devices. Previous data stays visible until the reply lands.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let service = self.service.clone();
        self.run_refresh(cx, false, move |found| {
            RefreshReply::read(service.as_ref(), found)
        });
    }

    /// A refresh the app starts on its own, so unfinished edits survive it.
    pub(crate) fn refresh_keeping_work(&mut self, cx: &mut Context<Self>) {
        let service = self.service.clone();
        self.run_refresh(cx, true, move |found| {
            RefreshReply::read(service.as_ref(), found)
        });
    }

    pub(crate) fn has_loaded(&self) -> bool {
        self.has_loaded
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn store_battery(&mut self, device: &DeviceId, battery: BatteryStatus) {
        if let Some(slot) = self.devices.iter_mut().find(|d| d.id() == device) {
            slot.battery = Some(battery);
        }
        self.sync_effective();
    }

    /// Switches dry-run mode. Device handles reopen in the new mode before any further write.
    pub fn set_dry_run(&mut self, dry_run: bool, cx: &mut Context<Self>) {
        if self.has_pending_writes() || dry_run == self.dry_run {
            return;
        }
        let service = self.service.clone();
        self.run_refresh(cx, false, move |found| {
            service.set_dry_run(dry_run);
            RefreshReply::read(service.as_ref(), found)
        });
    }

    fn run_refresh(
        &mut self,
        cx: &mut Context<Self>,
        keeps_work: bool,
        work: impl FnOnce(&mut dyn FnMut(&DeviceSnapshot)) -> RefreshReply + Send + 'static,
    ) {
        self.revision += 1;
        let revision = self.revision;
        self.is_loading = true;
        self.load_timing.cancel();
        self.load_timing = LoadTiming::start(&self.timing, self.dry_run);
        cx.notify();
        let (found_sender, found) = async_channel::unbounded();
        cx.spawn(async move |this, cx| {
            let reply = cx.background_spawn(async move {
                work(&mut move |snapshot: &DeviceSnapshot| {
                    let _ = found_sender.try_send(snapshot.clone());
                })
            });
            // Ends once the work drops the sender.
            while let Ok(snapshot) = found.recv().await {
                let shown = this.update(cx, |this, cx| this.show_found(revision, snapshot, cx));
                if shown.is_err() {
                    return;
                }
            }
            let reply = reply.await;
            let _ = this.update(cx, |this, cx| {
                this.finish_refresh(revision, keeps_work, reply, cx);
            });
        })
        .detach();
    }

    /// Lists a newly identified device while the refresh is still identifying others. A
    /// device already listed keeps its values until the whole list arrives.
    fn show_found(&mut self, revision: u64, found: DeviceSnapshot, cx: &mut Context<Self>) {
        if revision != self.revision {
            return;
        }
        self.mark_first_device(&found);
        if self.device(found.id()).is_some() {
            return;
        }
        if self.selected.is_none() {
            self.selected = Some(found.id().clone());
        }
        self.devices.push(found);
        self.request_sync(cx);
        cx.emit(TrayChanged);
        cx.notify();
    }

    fn mark_first_device(&mut self, device: &DeviceSnapshot) {
        if let Some(mut span) = self.load_timing.first_device.take() {
            span.text("device", &device.info.model_name);
        }
    }

    /// A device identified again keeps the values already on screen, still marked as
    /// loading, so the selection, tab and unsaved edits have something to stand on.
    fn keep_last_values(&self, found: DeviceSnapshot) -> DeviceSnapshot {
        if !found.is_loading {
            return found;
        }
        let Some(last) = self.device(found.id()) else {
            return found;
        };
        let mut kept = last.clone();
        kept.info = found.info;
        kept.capabilities = found.capabilities;
        kept.is_loading = true;
        kept.is_preview = false;
        kept
    }

    /// Starts the full read of every device still loading.
    fn load_pending_devices(&self, keeps_work: bool, cx: &mut Context<Self>) {
        for device in self.devices.iter().filter(|d| d.is_loading) {
            let device = device.id().clone();
            let service = self.service.clone();
            let revision = self.revision;
            cx.spawn(async move |this, cx| {
                loop {
                    let (service, id) = (service.clone(), device.clone());
                    let reply = cx
                        .background_spawn(async move { service.load_device(&id) })
                        .await;
                    if let Some(reply) = reply.transpose() {
                        let _ = this.update(cx, |this, cx| {
                            this.finish_load(revision, keeps_work, &device, reply, cx);
                        });
                        break;
                    }
                    cx.background_executor().timer(LOAD_RETRY_INTERVAL).await;
                    let is_current = this.read_with(cx, |this, _| this.revision == revision);
                    if !is_current.unwrap_or(false) {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    fn finish_load(
        &mut self,
        revision: u64,
        keeps_work: bool,
        device: &DeviceId,
        reply: CoreResult<DeviceSnapshot>,
        cx: &mut Context<Self>,
    ) {
        if revision != self.revision {
            return;
        }
        let Some(current) = self.device(device).filter(|d| d.is_loading) else {
            return;
        };
        let snapshot = reply.unwrap_or_else(|err| current.failed_to_load(err.to_string()));
        self.ensure_presets_for(&snapshot);
        self.store_snapshot(snapshot);
        if self.draft_device.as_ref() == Some(device) {
            self.renormalize_draft();
        }
        self.sync_packets();
        self.observe_batteries(cx);
        if self.selected.as_ref() == Some(device) {
            self.tester.clear_error();
            self.update_live_polling(cx);
            self.request_sync(cx);
        }
        if !self.has_loading_devices() {
            self.finish_loading(keeps_work, cx);
        }
        self.pump_queue(cx);
        cx.emit(TrayChanged);
        cx.notify();
    }

    /// Runs once every listed device has been read.
    fn finish_loading(&mut self, keeps_work: bool, cx: &mut Context<Self>) {
        if let Some(mut span) = self.load_timing.full_snapshot.take() {
            let warned = self
                .devices
                .iter()
                .filter(|d| !d.warnings.is_empty())
                .count();
            span.field("devices", &self.devices.len());
            span.field("warned", &warned);
        }
        let needs_reconnect = self.devices.iter().any(|d| {
            d.warnings
                .iter()
                .any(|w| crate::backend::is_disconnect_message(&w.message))
        });
        if needs_reconnect {
            self.schedule_auto_reconnect(keeps_work, cx);
        } else {
            self.reconnect_attempts = 0;
        }
    }

    fn ensure_presets_for(&mut self, device: &DeviceSnapshot) {
        if !device.has_preset_data() || !device.has_software_presets() {
            return;
        }
        if device.capabilities.has_pointer() {
            self.config
                .software_profiles
                .entry(device.id().as_str().to_owned())
                .or_insert_with(DeviceSoftwareProfiles::for_mouse);
        } else {
            self.config.ensure_software_profiles(device.id());
        }
    }

    /// Copies the packet log only while the inspector is on screen: it is large, and most
    /// runs never show it.
    fn sync_packets(&mut self) {
        let is_on_screen = self.show_dev_tools && self.is_inspector_open && self.has_window();
        self.packets = if is_on_screen {
            self.service.packet_log()
        } else {
            Vec::new()
        };
        self.suppressed_packets = self
            .packets
            .iter()
            .filter(|p| p.outcome == PacketOutcome::DryRunSuppressed)
            .count();
        self.formatted_packets = Arc::new(inspector_drawer::format_packets(&self.packets));
    }

    /// Clears panel-local edits (paired-key flow, lighting drag, macros). The unsaved
    /// device draft is separate: see [`Self::reset_draft`].
    fn clear_drafts(&mut self) {
        self.paired = hall_effect_panel::PairedKeysUi::default();
        self.lighting.clear_draft();
        self.macros_ui.clear_draft();
    }

    fn finish_refresh(
        &mut self,
        revision: u64,
        keeps_work: bool,
        reply: RefreshReply,
        cx: &mut Context<Self>,
    ) {
        if revision != self.revision {
            return;
        }
        let RefreshReply {
            devices,
            unavailable,
            dry_run,
        } = reply;
        self.is_loading = false;
        self.has_loaded = true;
        self.dry_run = dry_run;
        self.sync_packets();
        // A scan the user didn't ask for must not replace good data with an error.
        if keeps_work && devices.is_err() {
            self.load_timing.cancel();
            // Reads the failed scan superseded would otherwise never finish.
            self.load_pending_devices(keeps_work, cx);
            self.pump_queue(cx);
            cx.notify();
            return;
        }
        self.watch.unavailable = unavailable;
        let is_still_present = self.selected.as_ref().is_some_and(|id| {
            devices
                .as_ref()
                .is_ok_and(|list| list.iter().any(|d| d.id() == id))
        });
        if !keeps_work || !is_still_present {
            self.clear_drafts();
            self.keymap_ui.clear_history();
            self.apply_failure = None;
        }
        self.after_apply.clear();
        // Fresh handles hold whatever the device stores; the switcher re-checks every target.
        // An automatic scan only re-checks devices that left, or it would undo a preset the
        // user picked by hand during a game.
        let stayed: BTreeSet<String> = match &devices {
            Ok(list) if keeps_work => list
                .iter()
                .map(|d| d.id().as_str().to_owned())
                .filter(|id| self.devices.iter().any(|d| d.id().as_str() == id))
                .collect(),
            _ => BTreeSet::new(),
        };
        self.applied_targets.retain(|id, _| stayed.contains(id));
        self.auto_switch_retries
            .retain(|(id, _), _| stayed.contains(id));
        // A device that left or was read afresh owes no read-back.
        self.switch_settled
            .retain(|id, _| stayed.contains(id.as_str()));
        match devices {
            Ok(devices) => {
                let previous = self.selected.clone();
                let devices: Vec<DeviceSnapshot> = devices
                    .into_iter()
                    .map(|found| self.keep_last_values(found))
                    .collect();
                if let Some(first) = devices.first() {
                    self.mark_first_device(first);
                }
                // Unplugged mid-edit: set the edits aside until the device returns.
                if keeps_work && !is_still_present {
                    self.park_draft();
                }
                self.devices = devices;
                if !keeps_work {
                    self.banner = None;
                    self.banner_device = None;
                }
                if !is_still_present {
                    self.selected = self.devices.first().map(|d| d.id().clone());
                }
                if self.selected != previous {
                    self.reset_key_selection();
                    self.keymap_ui = keymap_panel::KeymapUi::default();
                    self.tester.reset();
                }
                for device in self.devices.clone() {
                    self.ensure_presets_for(&device);
                }
                // Unsaved edits survive a refresh while their device is still connected. An
                // automatic scan also keeps those of a device that left.
                if keeps_work {
                    for snapshot in self.devices.clone() {
                        self.renormalize_parked_draft(&snapshot);
                    }
                } else {
                    self.drop_parked_of_missing_devices();
                }
                if self.draft_device.as_ref() != self.selected.as_ref() {
                    self.reset_draft();
                    self.restore_parked_draft();
                }
                self.renormalize_draft();
                self.observe_batteries(cx);
                if self.devices.is_empty() {
                    self.load_timing.cancel();
                }
                if self.has_loading_devices() {
                    self.load_pending_devices(keeps_work, cx);
                } else {
                    self.finish_loading(keeps_work, cx);
                }
            }
            Err(err) => {
                self.load_timing.cancel();
                self.devices.clear();
                self.selected = None;
                self.parked.clear();
                self.reset_draft();
                self.reset_key_selection();
                self.banner_device = None;
                self.banner = Some(Banner {
                    title: "Couldn’t scan for devices".into(),
                    message: format!(
                        "{err}. Close vendor software that may hold the device, then refresh."
                    )
                    .into(),
                });
            }
        }
        self.tester.clear_error();
        self.update_live_polling(cx);
        self.request_sync(cx);
        self.pump_queue(cx);
        cx.emit(TrayChanged);
        cx.notify();
    }

    /// Clears the Triggers selection. `selected_key` keeps pointing at a real key so the
    /// editors can show values, but nothing is applied until a key is clicked.
    fn reset_key_selection(&mut self) {
        self.selected_key = KeyIndex::new(0);
        self.selected_keys = BTreeSet::new();
    }

    /// Validates and applies one change to the selected device.
    ///
    /// User edits are ignored while a write or refresh is running; their controls are
    /// disabled in that state, so nothing the user sees is silently dropped.
    pub(crate) fn apply_change(&mut self, change: SettingChange, cx: &mut Context<Self>) {
        let scope = DraftScope::of(&change);
        self.apply_changes(vec![change], JobOrigin::User(scope), cx);
    }

    /// Applies several changes to the selected device as one job, stopping at the first failure.
    pub(crate) fn apply_changes(
        &mut self,
        changes: Vec<SettingChange>,
        origin: JobOrigin,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy() || self.is_loading || self.is_selected_loading() {
            return;
        }
        let Some(device) = self.selected.clone() else {
            return;
        };
        self.enqueue(
            WriteJob {
                device,
                changes,
                origin,
            },
            cx,
        );
    }

    /// Queues a write job. A device's jobs run strictly one after another.
    pub(crate) fn enqueue(&mut self, job: WriteJob, cx: &mut Context<Self>) {
        self.forget_rewritten_key_settings(&job);
        self.remember_key_codes(&job);
        self.queue.push_back(job);
        self.pump_queue(cx);
        cx.notify();
    }

    fn pump_queue(&mut self, cx: &mut Context<Self>) {
        if self.is_loading {
            return;
        }
        // First, so that a queued edit waits for the device's real values.
        self.start_read_backs(cx);
        while let Some(ix) = next_startable(&self.queue, &self.in_flight, |device| {
            self.is_device_loading(device)
        }) && let Some(job) = self.queue.remove(ix)
        {
            self.in_flight
                .insert(job.device.clone(), job.origin.clone());
            *self.write_counts.entry(job.device.clone()).or_default() += 1;
            match job.origin {
                // Its writes are worked out only now, from what the keyboard holds.
                JobOrigin::ProfileSwitch {
                    slot,
                    is_software: true,
                    ..
                } => self.start_software_switch(job, slot, cx),
                _ => self.run_job(job, cx),
            }
        }
    }

    /// Reads back each device a profile switch left unconfirmed, once no further switch is
    /// queued for it and [`READ_BACK_SETTLE`] has passed since its last switch.
    fn start_read_backs(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let owed: Vec<DeviceId> = self
            .devices
            .iter()
            .filter(|d| d.is_unconfirmed && !d.is_loading)
            .map(DeviceSnapshot::id)
            .filter(|&id| !self.in_flight.contains_key(id))
            .filter(|&id| {
                self.switch_settled
                    .get(id)
                    .is_none_or(|&at| now.saturating_duration_since(at) >= READ_BACK_SETTLE)
            })
            .filter(|&id| {
                let next = self.queue.iter().find(|job| job.device == *id);
                !next.is_some_and(|job| matches!(job.origin, JobOrigin::ProfileSwitch { .. }))
            })
            .cloned()
            .collect();
        for device in owed {
            self.in_flight.insert(device.clone(), JobOrigin::ReadBack);
            let service = self.service.clone();
            let revision = self.revision;
            cx.spawn(async move |this, cx| {
                let id = device.clone();
                let reply = cx
                    .background_spawn(async move { service.read_back(&id) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.finish_read_back(&device, revision, reply, cx);
                });
            })
            .detach();
        }
    }

    fn finish_read_back(
        &mut self,
        device: &DeviceId,
        revision: u64,
        reply: CoreResult<DeviceSnapshot>,
        cx: &mut Context<Self>,
    ) {
        self.in_flight.remove(device);
        // A refresh since then reads the device itself. One that fails leaves the values
        // unconfirmed, so the queue asks again.
        if revision == self.revision {
            self.sync_packets();
            if let Ok(mut snapshot) = reply {
                snapshot.is_unconfirmed = false;
                let is_lost = snapshot
                    .warnings
                    .iter()
                    .any(|w| crate::backend::is_disconnect_message(&w.message));
                let name = snapshot.info.model_name.clone();
                self.store_snapshot(snapshot);
                self.observe_batteries(cx);
                if is_lost {
                    self.banner_device = Some(device.clone());
                    self.banner = Some(Banner {
                        title: format!("Couldn’t read {name} after switching its profile").into(),
                        message: "Refresh to verify its current state.".into(),
                    });
                    self.schedule_auto_reconnect(false, cx);
                } else {
                    self.reconnect_attempts = 0;
                }
            } else if let Some(slot) = self.devices.iter_mut().find(|d| d.id() == device) {
                // The device is gone from the service, which takes no writes for it until a
                // refresh has read it again.
                slot.is_unconfirmed = false;
            }
            self.renormalize_draft();
            self.request_sync(cx);
        }
        self.pump_queue(cx);
        cx.emit(TrayChanged);
        cx.notify();
    }

    /// Gives up `job`'s in-flight slot and puts it back at the head of the queue.
    pub(crate) fn requeue(&mut self, job: WriteJob, cx: &mut Context<Self>) {
        self.in_flight.remove(&job.device);
        self.queue.push_front(job);
        self.pump_queue(cx);
        cx.notify();
    }

    /// Writes `job`, which already holds its device's in-flight slot.
    pub(crate) fn run_job(&self, job: WriteJob, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let WriteJob {
            device,
            changes,
            origin,
        } = job;
        let is_switch = matches!(origin, JobOrigin::ProfileSwitch { .. });
        let writes = changes.len();
        cx.spawn(async move |this, cx| {
            let device_for_reply = device.clone();
            let reply = cx
                .background_spawn(async move {
                    if is_switch {
                        service.apply_switch(&device, changes)
                    } else {
                        service.apply_batch(&device, changes)
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let JobOrigin::ProfileSwitch {
                    detected: Some(detected),
                    ..
                } = origin
                {
                    this.log_switch_write(&device_for_reply, detected, writes, reply.1.is_none());
                }
                this.finish_job(&device_for_reply, &origin, reply, cx);
            });
        })
        .detach();
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn finish_job(
        &mut self,
        device: &DeviceId,
        origin: &JobOrigin,
        (last, failure): (Option<DeviceSnapshot>, Option<(usize, usize, ApplyError)>),
        cx: &mut Context<Self>,
    ) {
        self.in_flight.remove(device);
        if self.selected.as_ref() == Some(device) {
            self.paired.dragged_travel = None;
        }
        let has_failed = failure.is_some();
        // A software switch whose preset already matches the keyboard writes nothing.
        let has_written = last.is_some() || has_failed;
        self.sync_packets();
        if let Some(snapshot) = last {
            let needs_reconnect = snapshot
                .warnings
                .iter()
                .any(|w| crate::backend::is_disconnect_message(&w.message));
            self.store_snapshot(snapshot);
            self.observe_batteries(cx);
            if needs_reconnect {
                self.schedule_auto_reconnect(false, cx);
            } else {
                self.reconnect_attempts = 0;
            }
        }
        match failure {
            None => {
                if has_written
                    && !origin.is_background()
                    && self.banner_device.as_ref().is_none_or(|of| of == device)
                {
                    self.banner = None;
                    self.banner_device = None;
                }
                self.finish_origin(device, origin, cx);
            }
            Some((step, total, failure)) => {
                if let JobOrigin::ApplyDraft { steps } = origin {
                    self.finish_partial_apply(device, steps, step, &failure.error);
                }
                self.report_failure(device, origin, step, total, failure, cx);
            }
        }
        self.renormalize_draft();
        if matches!(origin, JobOrigin::ProfileSwitch { .. }) && has_written && !has_failed {
            self.settle_before_read_back(device, cx);
        }
        if let JobOrigin::ProfileSwitch {
            is_automatic: true, ..
        } = origin
        {
            self.pending_targets.remove(device.as_str());
            // The game may have changed during the write. Queued now, that switch goes
            // ahead of the read-back instead of waiting for the next poll behind it.
            if !has_failed && self.config.auto_switch_enabled && !self.is_loading {
                self.queue_auto_switch(device);
            }
            self.maybe_flush_switch_notification(cx);
            if let Some(timing) = self.switch_timing.as_mut() {
                timing.writes += usize::from(has_written);
                timing.failed += usize::from(has_failed);
            }
            self.finish_switch_timing();
        }
        self.request_sync(cx);
        self.pump_queue(cx);
        cx.emit(TrayChanged);
        cx.notify();
    }

    /// Holds `device`'s read-back for [`READ_BACK_SETTLE`] from now, then lets it run.
    fn settle_before_read_back(&mut self, device: &DeviceId, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        self.switch_settled.insert(device.clone(), now);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(READ_BACK_SETTLE).await;
            let _ = this.update(cx, |this, cx| {
                this.pump_queue(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn schedule_auto_reconnect(&mut self, keeps_work: bool, cx: &mut Context<Self>) {
        if self.reconnect_attempts >= 4 || self.is_loading {
            return;
        }
        self.reconnect_attempts += 1;
        let expected_rev = self.revision;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1200))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.revision == expected_rev && !this.has_pending_writes() && !this.is_loading {
                    if keeps_work {
                        this.refresh_keeping_work(cx);
                    } else {
                        this.refresh(cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn store_snapshot(&mut self, snapshot: DeviceSnapshot) {
        self.renormalize_parked_draft(&snapshot);
        if let Some(slot) = self.devices.iter_mut().find(|d| d.id() == snapshot.id()) {
            *slot = snapshot;
        }
        self.sync_effective();
    }

    fn finish_origin(&mut self, device: &DeviceId, origin: &JobOrigin, cx: &mut Context<Self>) {
        match origin {
            JobOrigin::User(scope) => {
                match scope {
                    // The macro editor belongs to the device on screen.
                    DraftScope::Macros if self.selected.as_ref() == Some(device) => {
                        self.macros_ui.clear_draft();
                    }
                    DraftScope::Macros | DraftScope::None => {}
                }
                // Keep the active software preset synchronized with every confirmed user edit.
                self.snapshot_active_software_preset(device);
            }
            JobOrigin::ApplyDraft { .. } => {
                self.finish_full_apply(device);
                self.snapshot_active_software_preset(device);
                if let Some(next) = self.after_apply.remove(device) {
                    self.run_after_apply(next, cx);
                }
            }
            JobOrigin::ProfileSwitch {
                slot,
                is_software,
                is_automatic,
                ..
            } => {
                if *is_software {
                    let profiles = self.config.ensure_software_profiles(device);
                    profiles.active_slot = *slot;
                    profiles.is_unconfirmed = false;
                    self.save_config();
                }
                if *is_automatic {
                    self.applied_targets
                        .insert(device.as_str().to_owned(), *slot);
                    self.auto_switch_retries
                        .remove(&(device.as_str().to_owned(), *slot));
                    self.record_auto_switch(device, *slot);
                }
            }
            JobOrigin::CalibrationStart => {
                self.calibration.is_starting = false;
                self.calibration.is_active = true;
                self.calibration.polls = 0;
            }
            JobOrigin::CalibrationPoll => self.calibration.polls += 1,
            JobOrigin::ReadBack => {}
        }
    }

    fn report_failure(
        &mut self,
        device: &DeviceId,
        origin: &JobOrigin,
        step: usize,
        total: usize,
        failure: ApplyError,
        cx: &mut Context<Self>,
    ) {
        if self.selected.as_ref() == Some(device) {
            self.paired.cancel_pick();
        }
        if matches!(origin, JobOrigin::CalibrationStart) {
            self.calibration.is_starting = false;
            self.calibration.is_active = false;
        }
        let refreshed = failure.refreshed_snapshot.is_some();
        let disconnect_failed = crate::backend::is_disconnect_message(&failure.error.to_string())
            || failure.refreshed_snapshot.as_ref().is_some_and(|s| {
                s.warnings
                    .iter()
                    .any(|w| crate::backend::is_disconnect_message(&w.message))
            });
        // Some of the target preset may have reached the keyboard, so it is in neither preset.
        let is_mixed = matches!(
            origin,
            JobOrigin::ProfileSwitch {
                is_software: true,
                ..
            }
        ) && (step > 0 || !failure.rejected_before_send)
            && !self.dry_run;
        if is_mixed {
            self.config.ensure_software_profiles(device).is_unconfirmed = true;
            self.save_config();
        }
        if let Some(snapshot) = failure.refreshed_snapshot {
            self.store_snapshot(*snapshot);
        }
        if disconnect_failed && !self.dry_run {
            self.schedule_auto_reconnect(false, cx);
        }
        let device_name = self
            .device(device)
            .map_or_else(|| device.to_string(), |d| d.info.model_name.clone());
        let step_note = if total > 1 {
            format!(
                " Step {} of {total} failed; earlier steps were applied.",
                step + 1
            )
        } else {
            String::new()
        };
        let message = if failure.rejected_before_send
            && matches!(failure.error, CoreError::UnsupportedCapability(_))
        {
            format!(
                "{device_name} doesn’t accept this change from AgnoPeriph ({}). Nothing was written.{step_note}",
                failure.error
            )
        } else if failure.rejected_before_send {
            format!(
                "{}. Nothing was written for this step. Adjust the value, or refresh if the device was disconnected.{step_note}",
                failure.error
            )
        } else if self.dry_run {
            format!(
                "{}. Dry run is enabled, so no write reached the device.{step_note}",
                failure.error
            )
        } else if refreshed {
            format!(
                "{}. Some frames may have already reached the device; the view was refreshed with the device’s current state.{step_note}",
                failure.error
            )
        } else {
            format!(
                "{}. Some frames may have already reached the device. Refresh to verify its current state.{step_note}",
                failure.error
            )
        };
        let message = if is_mixed {
            format!(
                "{message} No preset is updated from the keyboard until it switches again; pick a preset to rewrite it."
            )
        } else {
            message
        };
        let title = match origin {
            JobOrigin::ProfileSwitch {
                is_automatic: true, ..
            } => format!("Couldn’t switch {device_name} automatically"),
            JobOrigin::ProfileSwitch { .. } => format!("Couldn’t switch {device_name}’s profile"),
            _ => "Couldn’t apply the change".to_owned(),
        };
        if let JobOrigin::ProfileSwitch {
            slot,
            is_automatic: true,
            ..
        } = origin
        {
            let retry_key = (device.as_str().to_owned(), *slot);
            let can_retry = !failure.rejected_before_send && !self.dry_run;
            let retries = self.auto_switch_retries.entry(retry_key).or_insert(0);
            if can_retry && *retries == 0 {
                // Allow one automatic retry on the next process poll for transient HID hiccups
                // so closing a game still reverts to the desktop profile without manual refresh.
                *retries = 1;
            } else {
                // Remember the failed target so the switcher doesn't retry it every poll.
                self.applied_targets
                    .insert(device.as_str().to_owned(), *slot);
            }
        }
        self.banner_device = Some(device.clone());
        self.banner = Some(Banner {
            title: title.into(),
            message: message.into(),
        });
    }

    /// Shows `device`. Each device keeps its own unsaved edits.
    pub fn select_device(&mut self, device: DeviceId, cx: &mut Context<Self>) {
        if self.route == Route::Device && self.selected.as_ref() == Some(&device) {
            return;
        }
        let changed = self.selected.as_ref() != Some(&device);
        self.route = Route::Device;
        if changed {
            self.park_draft();
            self.selected = Some(device);
            self.reset_key_selection();
            self.clear_drafts();
            self.reset_draft();
            self.restore_parked_draft();
            self.keymap_ui = keymap_panel::KeymapUi::default();
            self.lighting = rgb_panel::LightingUi::default();
            self.macros_ui = macro_panel::MacroUi::default();
            self.tester.reset();
        }
        self.smooth_scroll.reset();
        self.tester.clear_error();
        self.update_live_polling(cx);
        self.request_sync(cx);
        cx.notify();
    }

    pub fn open_game_profiles(&mut self, cx: &mut Context<Self>) {
        if self.route != Route::GameProfiles {
            self.route = Route::GameProfiles;
            self.is_changes_open = false;
            self.smooth_scroll.reset();
            self.tester.clear_error();
            self.update_live_polling(cx);
            cx.notify();
        }
    }

    pub fn open_settings(&mut self, cx: &mut Context<Self>) {
        if self.route != Route::Settings {
            self.route = Route::Settings;
            self.is_changes_open = false;
            self.smooth_scroll.reset();
            self.tester.clear_error();
            self.update_live_polling(cx);
            cx.notify();
        }
    }

    pub fn set_keyboard_tab(&mut self, tab: KeyboardTab, cx: &mut Context<Self>) {
        if self.keyboard_tab != tab {
            self.keyboard_tab = tab;
            self.paired.cancel_pick();
            self.smooth_scroll.reset();
            self.tester.clear_error();
            self.update_live_polling(cx);
            self.request_sync(cx);
            cx.notify();
        }
    }

    /// Tabs the selected device offers, in order.
    pub fn keyboard_tabs(&self) -> Vec<KeyboardTab> {
        let Some(device) = self.selected_device() else {
            return Vec::new();
        };
        let caps = device.capabilities;
        KeyboardTab::ALL
            .into_iter()
            .filter(|tab| match tab {
                KeyboardTab::Sensor => caps.has_pointer(),
                KeyboardTab::Triggers => caps.has_hall_effect(),
                KeyboardTab::Keybinds => caps.has_keymap(),
                KeyboardTab::Lighting => caps.has_rgb(),
                KeyboardTab::Macros => caps.has_macros(),
                KeyboardTab::Advanced => caps.has_keyboard_config(),
            })
            .collect()
    }

    /// Moves to the next (`forward`) or previous tab, wrapping around.
    pub fn cycle_keyboard_tab(&mut self, forward: bool, cx: &mut Context<Self>) {
        let tabs = self.keyboard_tabs();
        // A loading device shows no tabs, and keeps the one it will return to.
        if tabs.is_empty() || self.route != Route::Device || self.is_selected_loading() {
            return;
        }
        let shown = self.keyboard_tab();
        let current = tabs.iter().position(|t| *t == shown).unwrap_or(0);
        let next = if forward {
            (current + 1) % tabs.len()
        } else {
            (current + tabs.len() - 1) % tabs.len()
        };
        self.set_keyboard_tab(tabs[next], cx);
    }

    /// Feeds `key` to a pending paired-key pick. Returns `false` when no pick is armed.
    ///
    /// A key already bound to an advanced function (RS, SOCD, DKS, MT, TGL) is refused
    /// with an inline note and the pick stays armed, so the user can choose another key.
    fn route_pick(&mut self, key: KeyIndex, cx: &mut Context<Self>) -> bool {
        if self.paired.pick.is_none() {
            return false;
        }
        let owner = self.selected_device().and_then(|device| {
            crate::backend::occupied_advanced_keys(device)
                .get(&key)
                .copied()
        });
        if let Some(owner) = owner {
            let label = self
                .selected_device()
                .and_then(|d| {
                    d.hall_effect
                        .as_ref()
                        .map(|he| crate::keymap::KeyLayout::for_device(&d.info, &he.capabilities))
                })
                .map_or_else(|| format!("Key {}", key.value()).into(), |l| l.label(key));
            let owner = hall_effect_panel::PairedMode::title_of_owner(owner);
            self.paired.conflict =
                Some(format!("{label} is already used by {owner}. Remove it there first.").into());
        } else {
            self.paired.conflict = None;
            self.paired.accept_pick(key);
        }
        cx.notify();
        true
    }

    /// Triggers matrix click: adds an unselected key, removes a selected one.
    ///
    /// Keys owned by RS or SOCD are managed by their pair's dedicated travel and Rapid Trigger
    /// settings, so clicking them outside a pick focuses that mode instead of selecting them
    /// for regular per-key actuation edits.
    pub fn toggle_key(&mut self, key: KeyIndex, cx: &mut Context<Self>) {
        if self.route_pick(key, cx) {
            return;
        }
        if let Some(pair_mode) = self.pair_managed_mode(key) {
            self.selected_keys.remove(&key);
            self.set_paired_mode(pair_mode, cx);
            return;
        }
        if self.selected_keys.remove(&key) {
            if self.selected_key == key
                && let Some(&next) = self.selected_keys.iter().next_back()
            {
                self.selected_key = next;
            }
        } else {
            self.selected_keys.insert(key);
            self.selected_key = key;
        }
        self.history.end_group();
        self.request_sync(cx);
        cx.notify();
    }

    /// Returns the paired mode (`Socd` or `RapidSwitch`) owning `key`, if any.
    pub(crate) fn pair_managed_mode(&self, key: KeyIndex) -> Option<hall_effect_panel::PairedMode> {
        let he = self.hall_effect_state()?;
        if he
            .snapshot
            .socd_pairs
            .iter()
            .any(|p| p.key_a == key || p.key_b == key)
        {
            return Some(hall_effect_panel::PairedMode::Socd);
        }
        if he
            .snapshot
            .rapid_switch_pairs
            .iter()
            .any(|p| p.key_a == key || p.key_b == key)
        {
            return Some(hall_effect_panel::PairedMode::RapidSwitch);
        }
        None
    }

    /// Selects `key` alone, or toggles it in a multi-key selection when `extend` is set.
    pub fn select_key(&mut self, key: KeyIndex, extend: bool, cx: &mut Context<Self>) {
        if self.route_pick(key, cx) {
            return;
        }
        if extend {
            if self.selected_keys.contains(&key) && self.selected_keys.len() > 1 {
                self.selected_keys.remove(&key);
                if self.selected_key == key {
                    self.selected_key = *self.selected_keys.iter().next().unwrap_or(&key);
                }
            } else {
                self.selected_keys.insert(key);
                self.selected_key = key;
            }
        } else {
            if self.selected_key == key && self.selected_keys.len() == 1 {
                return;
            }
            self.selected_key = key;
            self.selected_keys = BTreeSet::from([key]);
        }
        self.history.end_group();
        self.request_sync(cx);
        cx.notify();
    }

    pub fn toggle_inspector(&mut self, cx: &mut Context<Self>) {
        self.is_inspector_open = !self.is_inspector_open;
        self.sync_packets();
        cx.notify();
    }

    pub fn clear_packets(&mut self, cx: &mut Context<Self>) {
        // Clearing only touches the sink's internal log buffer, never the HID state mutex.
        self.service.clear_packet_log();
        self.sync_packets();
        cx.notify();
    }

    /// Persists the configuration off the UI thread. The newest snapshot always wins.
    pub(crate) fn save_config(&self) {
        if self.config_error.is_some() {
            return;
        }
        let queue = self.config_save.clone();
        {
            let mut state = crate::backend_lock(&queue);
            state.pending = Some(self.config.clone());
            if state.worker_running {
                return;
            }
            state.worker_running = true;
        }
        let system = self.system.clone();
        std::thread::spawn(move || {
            loop {
                let config = {
                    let mut state = crate::backend_lock(&queue);
                    let Some(config) = state.pending.take() else {
                        state.worker_running = false;
                        break;
                    };
                    config
                };
                let _ = system.save_config(&config);
            }
        });
    }

    pub fn set_close_to_tray(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.config.close_to_tray == enabled {
            return;
        }
        self.config.close_to_tray = enabled;
        if self.config.start_with_windows {
            let _ = self.system.set_start_with_windows(true, enabled);
        }
        self.save_config();
        cx.notify();
    }

    pub fn set_start_with_windows(&mut self, enabled: bool, cx: &mut Context<Self>) {
        match self
            .system
            .set_start_with_windows(enabled, self.config.close_to_tray)
        {
            Ok(()) => {
                self.config.start_with_windows = enabled;
                self.save_config();
            }
            Err(err) => {
                self.banner_device = None;
                self.banner = Some(Banner {
                    title: "Couldn’t change Start with Windows".into(),
                    message: format!("{err}.").into(),
                });
            }
        }
        cx.notify();
    }

    pub fn set_theme_mode(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        Theme::change(mode, None, cx);
        self.config.theme_mode = mode;
        self.save_config();
        cx.notify();
    }

    pub fn set_accent(&mut self, accent: Accent, cx: &mut Context<Self>) {
        self.config.accent = accent;
        // The mode on screen wins over the saved one, so changing accent never flips themes.
        crate::design::apply(cx.theme().mode, accent, cx);
        self.save_config();
        cx.notify();
    }

    // ---- Game Profile switcher -------------------------------------------------------

    /// Checks for games every [`PROCESS_POLL_INTERVAL`], and sooner when the foreground
    /// window changes. Only the poll notices a game that exits or never takes the foreground.
    fn spawn_process_watcher(
        system: &Arc<dyn SystemIntegration>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        // One slot: signals arriving while a check is already due ask for that same check.
        let (signals, due) = async_channel::bounded(1);
        let foreground = signals.clone();
        let hook = system.watch_foreground(Box::new(move || {
            let _ = foreground.try_send(WatchSignal::Foreground);
        }));
        cx.spawn(async move |this, cx| {
            let _hook = hook;
            let executor = cx.background_executor().clone();
            let _poll = cx.background_spawn(async move {
                while !signals.is_closed() {
                    executor.timer(PROCESS_POLL_INTERVAL).await;
                    let _ = signals.try_send(WatchSignal::Poll);
                }
            });
            let mut watcher = None;
            while let Ok(signal) = due.recv().await {
                if signal == WatchSignal::Foreground {
                    cx.background_executor().timer(FOREGROUND_DEBOUNCE).await;
                    // The rest of the burst is covered by this check.
                    let _ = due.try_recv();
                }
                let Ok((enabled, has_games, has_defaults)) = this.update(cx, |this, _| {
                    this.process_checks += 1;
                    (
                        this.config.auto_switch_enabled,
                        this.config
                            .game_profiles
                            .iter()
                            .any(|profile| profile.enabled),
                        this.active_game.is_some() || !this.config.default_targets.is_empty(),
                    )
                }) else {
                    break;
                };
                if enabled && has_games {
                    let mut process_table =
                        watcher.take().unwrap_or_else(ActiveProcessWatcher::new);
                    let process_table = cx
                        .background_spawn(async move {
                            process_table.refresh();
                            process_table
                        })
                        .await;
                    watcher = Some(process_table);
                } else {
                    watcher = None;
                    if !enabled || !has_defaults {
                        continue;
                    }
                }
                let none = HashSet::new();
                let exes = watcher
                    .as_ref()
                    .map_or(&none, ActiveProcessWatcher::running_exes);
                let focus = watcher
                    .as_ref()
                    .map_or(Focus::Unknown, ActiveProcessWatcher::focus);
                if this
                    .update(cx, |this, cx| this.handle_processes(exes, focus, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    fn spawn_hardware_watcher(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(HARDWARE_SYNC_INTERVAL).await;
                if this.update(cx, Self::sync_hardware_now).is_err() {
                    break;
                }
            }
        })
    }

    /// Runs one lightweight read-only check for direct onboard hardware edits (such as
    /// `Fn + RGB` lighting or Win Lock toggles on wired keyboards) and auto-saves any
    /// detected change into the active software preset. Does nothing without a window.
    pub fn sync_hardware_now(&mut self, cx: &mut Context<Self>) {
        if !self.has_window()
            || self.syncing_hardware
            || self.is_loading
            || self.is_calibrating()
            || !self.has_loaded
        {
            return;
        }
        let targets: Vec<DeviceId> = self
            .devices
            .iter()
            .filter(|d| {
                d.info.connection == ConnectionKind::WiredUsb
                    && !d.is_loading
                    && d.failed_read().is_none()
                    && (d.capabilities.has_rgb()
                        || d.capabilities.has_keyboard_config()
                        || d.capabilities.has_profiles())
                    && !d.is_preview
                    && !self.has_pending_writes_for(d.id())
                    && !self.has_unsaved(d.id())
                    && !self.pending_targets.contains(d.id().as_str())
                    && !(self.selected.as_ref() == Some(d.id()) && self.lighting.drag.is_some())
            })
            .map(|d| d.id().clone())
            .collect();
        if targets.is_empty() {
            return;
        }

        self.syncing_hardware = true;
        let revision = self.revision;
        let write_counts = self.write_counts.clone();
        let service = self.service.clone();
        cx.spawn(async move |this, cx| {
            let updates = cx
                .background_spawn(async move {
                    let mut changed = Vec::new();
                    for id in targets {
                        if let Ok(Some(snapshot)) = service.sync_hardware_state(&id) {
                            changed.push(snapshot);
                        }
                    }
                    changed
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_hardware_sync(revision, &write_counts, updates, cx);
            });
        })
        .detach();
    }

    fn finish_hardware_sync(
        &mut self,
        revision: u64,
        write_counts: &BTreeMap<DeviceId, u64>,
        updates: Vec<DeviceSnapshot>,
        cx: &mut Context<Self>,
    ) {
        self.syncing_hardware = false;
        if revision != self.revision || updates.is_empty() {
            return;
        }
        let mut any_applied = false;
        let mut selected_updated = false;
        for snapshot in updates {
            let id = snapshot.id().clone();
            if self.is_loading
                || self.is_device_loading(&id)
                || self.has_pending_writes_for(&id)
                // A write since the read holds newer values.
                || self.write_counts.get(&id) != write_counts.get(&id)
                || self.is_calibrating()
                || self.pending_targets.contains(id.as_str())
                || self.has_unsaved(&id)
                || (self.selected.as_ref() == Some(&id) && self.lighting.drag.is_some())
                || self.device(&id).is_some_and(|d| d.is_preview)
            {
                continue;
            }
            let preset_changed = self.device(&id).is_some_and(|prev| {
                prev.rgb != snapshot.rgb || prev.keyboard_config != snapshot.keyboard_config
            });
            self.store_snapshot(snapshot);
            if preset_changed {
                // Persist direct onboard keyboard edits (e.g. Fn + RGB) into the active
                // software preset so later game-profile switches restore them cleanly.
                self.snapshot_active_software_preset(&id);
            }
            if self.selected.as_ref() == Some(&id) {
                self.lighting.clear_draft();
                selected_updated = true;
            }
            any_applied = true;
        }
        if any_applied {
            self.observe_batteries(cx);
            if selected_updated {
                self.request_sync(cx);
            }
            cx.emit(TrayChanged);
            cx.notify();
        }
    }

    /// Matches running executables against Game Profiles and queues profile switches,
    /// with nothing known about the foreground window.
    pub fn handle_running_exes(&mut self, running: &HashSet<String>, cx: &mut Context<Self>) {
        self.handle_processes(running, Focus::Unknown, cx);
    }

    /// Picks the Game Profile for the running executables and the foreground window (see
    /// [`AppConfig::match_active_game`]) and queues profile switches.
    ///
    /// The process watcher calls this every [`PROCESS_POLL_INTERVAL`] and after foreground
    /// changes; tests call it directly.
    pub fn handle_processes(
        &mut self,
        running: &HashSet<String>,
        focus: Focus<'_>,
        cx: &mut Context<Self>,
    ) {
        let matched = self
            .config
            .match_active_game(running, focus, self.active_game.as_deref())
            .map(|p| p.id.clone());
        let matched = self.hold_focus_leave(running, matched, cx);
        self.set_active_game(matched, cx);
    }

    /// With focus-based switching, keeps a game that is still running active until another
    /// window has been in front for [`FOCUS_LEAVE_DELAY`], and checks again then. Returns
    /// the game to make active now.
    fn hold_focus_leave(
        &mut self,
        running: &HashSet<String>,
        matched: Option<String>,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let is_running = |id: &str| {
            self.config
                .game_profile(id)
                .is_some_and(|p| p.enabled && running.contains(&p.normalized_exe()))
        };
        let is_leaving = self.config.focus_switch_enabled
            && self.config.auto_switch_enabled
            && matched != self.active_game
            && self.active_game.as_deref().is_some_and(is_running);
        if !is_leaving {
            self.focus_leave = None;
            return matched;
        }
        let now = cx.background_executor().now();
        let leave = match self.focus_leave.take() {
            Some(leave) if leave.target == matched => leave,
            _ => {
                let leave = FocusLeave {
                    target: matched.clone(),
                    since: now,
                };
                Self::schedule_focus_leave(leave.clone(), cx);
                leave
            }
        };
        if now.saturating_duration_since(leave.since) >= FOCUS_LEAVE_DELAY {
            return matched;
        }
        self.focus_leave = Some(leave);
        self.active_game.clone()
    }

    /// Makes `leave` happen after [`FOCUS_LEAVE_DELAY`], unless another check has replaced
    /// or dropped it by then.
    fn schedule_focus_leave(leave: FocusLeave, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FOCUS_LEAVE_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this.focus_leave.as_ref() == Some(&leave) {
                    this.focus_leave = None;
                    this.set_active_game(leave.target, cx);
                }
            });
        })
        .detach();
    }

    /// Makes `matched` the active game, or the desktop for `None`, and queues the switches
    /// that the devices need for it.
    fn set_active_game(&mut self, matched: Option<String>, cx: &mut Context<Self>) {
        let previous_game = self.active_game.clone();
        let mut changed = false;
        if matched != previous_game {
            self.active_game = matched;
            self.applied_targets.clear();
            self.auto_switch_retries.clear();
            self.auto_switch_note = None;
            // Focus-based switching changes presets at every alt-tab, too often to announce.
            self.pending_switch_notice = if self.config.auto_switch_enabled
                && self.config.notify_on_game_switch
                && !self.config.focus_switch_enabled
                && (self.active_game.is_some() || previous_game.is_some())
            {
                let game_name = self
                    .active_game
                    .as_deref()
                    .and_then(|id| self.config.game_profile(id))
                    .map(|p| p.name.clone());
                Some(PendingSwitchNotice {
                    game_name,
                    applied: Vec::new(),
                })
            } else {
                None
            };
            self.game_detected = Some(Instant::now());
            self.start_switch_timing();
            changed = true;
        }
        if !self.config.auto_switch_enabled || self.is_loading {
            if changed {
                cx.emit(TrayChanged);
                cx.notify();
            }
            return;
        }
        let devices: Vec<DeviceId> = self.devices.iter().map(|d| d.id().clone()).collect();
        for device in devices {
            changed |= self.queue_auto_switch(&device);
        }
        self.maybe_flush_switch_notification(cx);
        self.finish_switch_timing();
        if changed {
            self.pump_queue(cx);
            cx.emit(TrayChanged);
            cx.notify();
        }
    }

    /// Queues the switch `device` still needs for the active game or the desktop, if any.
    fn queue_auto_switch(&mut self, device: &DeviceId) -> bool {
        let key = device.as_str();
        let Some(&slot) = self.current_targets().and_then(|t| t.get(key)) else {
            return false;
        };
        // One still loading is left unmarked, so a later poll switches it. A device with
        // unsaved edits switches once they are applied or discarded.
        if !self
            .device(device)
            .is_some_and(DeviceSnapshot::has_preset_data)
            || self.has_unsaved(device)
            || self.applied_targets.get(key) == Some(&slot)
            || self.pending_targets.contains(key)
        {
            return false;
        }
        // After a failed switch the keyboard may hold another preset's values whatever the
        // slot says, so it is rewritten.
        if self.current_slot(device) == Some(slot) && !self.config.is_switch_unconfirmed(device) {
            self.applied_targets.insert(key.to_owned(), slot);
            return false;
        }
        let Some(job) = self.profile_switch_job(device, slot, true) else {
            return false;
        };
        self.pending_targets.insert(key.to_owned());
        self.queue.push_back(job);
        true
    }

    /// Logs the time from detecting a game change to `device`'s last write for it.
    fn log_switch_write(&mut self, device: &DeviceId, detected: Instant, writes: usize, ok: bool) {
        // A later switch for the same game change, such as after a refresh, wasn't waiting.
        if !self.timing.is_enabled()
            || self.switch_logged.insert(device.clone(), detected) == Some(detected)
        {
            return;
        }
        let mut span = self.timing.span_since("switch_write", detected);
        if let Some(snapshot) = self.device(device) {
            span.text("device", &snapshot.info.model_name);
        }
        span.field("writes", &writes);
        span.field("ok", &ok);
        span.field("dry_run", &self.dry_run);
    }

    /// The presets the active game, or else the desktop, assigns to devices.
    fn current_targets(&self) -> Option<&BTreeMap<String, u8>> {
        match self.active_game.as_deref() {
            Some(id) => self.config.game_profile(id).map(|p| &p.device_targets),
            None => Some(&self.config.default_targets),
        }
    }

    fn start_switch_timing(&mut self) {
        self.cancel_switch_timing();
        if !self.config.auto_switch_enabled || !self.timing.is_enabled() {
            return;
        }
        let mut span = self.timing.span("game_switch");
        let game = self
            .active_game
            .as_deref()
            .and_then(|id| self.config.game_profile(id))
            .map_or("desktop", |p| p.name.as_str());
        span.text("game", game);
        span.field("dry_run", &self.dry_run);
        self.switch_timing = Some(SwitchTiming {
            span,
            writes: 0,
            failed: 0,
        });
    }

    pub(crate) fn cancel_switch_timing(&mut self) {
        if let Some(timing) = self.switch_timing.take() {
            timing.span.cancel();
        }
    }

    /// Writes the switch timing once no device still has a write queued, in flight or waiting
    /// for its retry. Devices held back by unsaved edits are counted, not waited for.
    fn finish_switch_timing(&mut self) {
        if self.switch_timing.is_none() || self.is_loading || !self.pending_targets.is_empty() {
            return;
        }
        let targets = self.current_targets();
        let mut deferred = 0_usize;
        for device in &self.devices {
            let id = device.id();
            let Some(slot) = targets.and_then(|t| t.get(id.as_str())) else {
                continue;
            };
            // A failed read holds a device back too; a loading one is waited for.
            if self.has_unsaved(id) || (!device.is_loading && !device.has_preset_data()) {
                deferred += 1;
            } else if self.applied_targets.get(id.as_str()) != Some(slot) {
                return;
            }
        }
        if let Some(mut timing) = self.switch_timing.take() {
            timing.span.field("writes", &timing.writes);
            timing.span.field("failed", &timing.failed);
            timing.span.field("deferred", &deferred);
        }
    }

    fn record_auto_switch(&mut self, device: &DeviceId, slot: u8) {
        // A switch overtaken by another game change is followed by one that reports instead.
        let is_wanted = self.current_targets().and_then(|t| t.get(device.as_str())) == Some(&slot);
        if self.pending_switch_notice.is_none() || !is_wanted {
            return;
        }
        let device_name = self
            .device(device)
            .map_or_else(|| device.to_string(), |d| d.info.model_name.clone());
        let preset_name = self.config.preset_name(device, ProfileSlot::new(slot));
        if let Some(notice) = self.pending_switch_notice.as_mut() {
            notice.applied.push((device_name, preset_name));
        }
    }

    fn maybe_flush_switch_notification(&mut self, cx: &mut Context<Self>) {
        let targets = self.current_targets();
        let is_awaiting_load = self
            .devices
            .iter()
            .any(|d| d.is_loading && targets.is_some_and(|t| t.contains_key(d.id().as_str())));
        if !self.pending_targets.is_empty() || is_awaiting_load {
            return;
        }
        let Some(notice) = self.pending_switch_notice.take() else {
            return;
        };
        if !self.config.notify_on_game_switch || notice.applied.is_empty() {
            return;
        }
        let (title, body) =
            crate::system::format_switch_notification(notice.game_name.as_deref(), &notice.applied);
        let system = self.system.clone();
        cx.background_spawn(async move {
            let _ = system.send_notification(&title, &body);
        })
        .detach();
    }

    /// The device's active profile slot: onboard for hardware profiles, host-managed otherwise.
    pub fn current_slot(&self, device: &DeviceId) -> Option<u8> {
        let snapshot = self.device(device)?;
        if snapshot.is_loading {
            return None;
        }
        if let Some(profiles) = &snapshot.profiles {
            return Some(profiles.snapshot.active_slot.index());
        }
        self.config
            .software_profiles
            .get(device.as_str())
            .map(|sw| sw.active_slot)
    }

    /// Builds the job that activates `slot` on `device`.
    ///
    /// A host-managed switch (ATK RS7) gets its writes when it starts, see
    /// [`Self::start_software_switch`].
    pub(crate) fn profile_switch_job(
        &self,
        device: &DeviceId,
        slot: u8,
        is_automatic: bool,
    ) -> Option<WriteJob> {
        let snapshot = self.device(device)?;
        // Which kind of switch it takes is only known once the device has been read.
        if snapshot.is_loading {
            return None;
        }
        let is_software = snapshot.profiles.is_none();
        let changes = if is_software {
            Vec::new()
        } else {
            vec![SettingChange::Profile(ProfileSlot::new(slot))]
        };
        Some(WriteJob {
            device: device.clone(),
            changes,
            origin: JobOrigin::ProfileSwitch {
                slot,
                is_software,
                is_automatic,
                detected: self.game_detected.filter(|_| is_automatic),
            },
        })
    }

    // ---- Control events --------------------------------------------------------------

    pub(crate) fn on_slider(
        &mut self,
        role: SliderRole,
        value: f32,
        released: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match role {
            SliderRole::Travel
            | SliderRole::RtPress
            | SliderRole::RtRelease
            | SliderRole::NewPairTravel
            | SliderRole::PairTravel(_) => {
                hall_effect_panel::on_slider(self, role, value, released, cx);
            }
            SliderRole::Brightness | SliderRole::Speed => {
                rgb_panel::on_slider(self, role, value, released, window, cx);
            }
        }
    }

    pub(crate) fn on_input(
        &mut self,
        role: InputRole,
        event: &InputEvent,
        value: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match role {
            InputRole::Hex => rgb_panel::on_hex_input(self, event, &value, window, cx),
            InputRole::KeySearch => {
                if matches!(event, InputEvent::Change) {
                    self.keymap_ui.search = value;
                    cx.notify();
                }
            }
            InputRole::GameSearch => {
                if matches!(event, InputEvent::Change) {
                    self.games_ui.search = value;
                    cx.notify();
                }
            }
            InputRole::Rename
            | InputRole::ManualName
            | InputRole::ManualExe
            | InputRole::ProfileExe => {
                if let InputEvent::PressEnter { .. } = event {
                    game_profiles_view::on_enter(self, role, window, cx);
                }
            }
        }
    }

    // ---- Header and chrome -----------------------------------------------------------

    fn request_dry_run_change(
        &mut self,
        dry_run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_pending_writes() || self.is_loading || dry_run == self.dry_run {
            return;
        }
        if dry_run {
            self.set_dry_run(true, cx);
            return;
        }
        let app = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let app = app.clone();
            alert
                .confirm()
                .title("Enable live device writes?")
                .description(
                    "Changes will be sent directly to connected peripherals. Fully exit each vendor’s own software, including system tray icons, before continuing.",
                )
                .ok_text("Enable live writes")
                .ok_variant(ButtonVariant::Warning)
                .cancel_text("Keep dry run")
                .on_ok(move |_, _, cx| {
                    let _ = app.update(cx, |this, cx| this.set_dry_run(false, cx));
                    true
                })
        });
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        let next = if cx.theme().mode.is_dark() {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        self.set_theme_mode(next, cx);
    }

    fn dismiss_banner(&mut self, cx: &mut Context<Self>) {
        self.banner = None;
        self.banner_device = None;
        cx.notify();
    }

    pub(crate) fn show_banner(
        &mut self,
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
    ) {
        self.banner_device = None;
        self.banner = Some(Banner {
            title: title.into(),
            message: message.into(),
        });
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let shortcuts = crate::dirty_bar::shortcuts_button(self, cx);
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let write_state = if self.dry_run {
            Tag::secondary().small().child("Writes held back")
        } else {
            Tag::warning().small().child("Writes go to devices")
        };
        let locked = self.has_pending_writes() || self.is_loading;

        TitleBar::new()
            .h_10()
            .bg(theme.title_bar)
            .border_color(theme.border)
            .child(
                h_flex()
                    .id("header")
                    .gap(dp(9.))
                    .min_w_0()
                    .child(logo_mark(theme))
                    .child(
                        div()
                            .font_family(DISPLAY_FONT)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(dp(15.))
                            .child("AgnoPeriph"),
                    )
                    .child(
                        div()
                            .ml(dp(3.))
                            .text_size(dp(12.5))
                            .text_color(theme.muted_foreground)
                            .child(
                                if self.devices.is_empty() && !self.watch.unavailable.is_empty() {
                                    "No devices open".to_owned()
                                } else {
                                    device_count_label(self.devices.len())
                                },
                            ),
                    ),
            )
            .child(
                h_flex()
                    // The title bar is a native drag area. Without occluding it here, Windows
                    // treats a press on these controls as a window move and swallows the click.
                    .occlude()
                    .gap_1p5()
                    .pr_2()
                    .when(self.show_dev_tools, |this| {
                        this.child(
                            MarkedSwitch::new("dry-run")
                                .label("Dry run")
                                .checked(self.dry_run)
                                .disabled(locked)
                                .tooltip("Validate and log writes without sending them to devices")
                                .on_change(cx.listener(|this, checked: &bool, window, cx| {
                                    this.request_dry_run_change(*checked, window, cx);
                                })),
                        )
                        .child(write_state)
                        .child(div().w_px().h_4().mx_1().bg(theme.border))
                    })
                    .child(
                        Button::new("refresh")
                            .ghost()
                            .small()
                            .text_color(theme.muted_foreground)
                            .icon(IconName::RefreshCw)
                            .label("Refresh")
                            .loading(self.is_loading)
                            .disabled(self.has_pending_writes())
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .child(shortcuts)
                    .child(
                        Button::new("theme-toggle")
                            .ghost()
                            .small()
                            .icon(if is_dark {
                                IconName::Sun
                            } else {
                                IconName::Moon
                            })
                            .tooltip(if is_dark {
                                "Use light appearance"
                            } else {
                                "Use dark appearance"
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx))),
                    )
                    .when(self.show_dev_tools, |this| {
                        this.child(
                            Button::new("inspector-toggle")
                                .ghost()
                                .small()
                                .icon(IconName::PanelBottom)
                                .selected(self.is_inspector_open)
                                .tooltip("HID packet inspector")
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_inspector(cx))),
                        )
                    })
                    .child(div().w_px().h_4().ml_1().bg(theme.border)),
            )
    }

    /// Builds a Markdown diagnostic report (selected device state, active error/warnings,
    /// and recent TX/RX HID hex frames) suitable for bug reports and `MockHidTransport` replay.
    pub fn diagnostic_report(&self) -> String {
        inspector_drawer::build_diagnostic_report(self)
    }

    /// Copies [`Self::diagnostic_report`] to the OS clipboard and shows a confirmation toast.
    pub fn copy_diagnostics(&self, window: &mut Window, cx: &mut Context<Self>) {
        let report = self.diagnostic_report();
        cx.write_to_clipboard(ClipboardItem::new_string(report));
        window.push_notification(
            gpui_kit::component::notification::Notification::success(
                "Copied diagnostic report to clipboard.",
            ),
            cx,
        );
    }

    fn render_notices(&self, cx: &mut Context<Self>) -> Div {
        let config_notice = crate::config_notice::render(self, cx);
        let update = crate::updates::render_notice(self, cx);
        v_flex()
            .gap_3()
            .when_some(config_notice, gpui_kit::ParentElement::child)
            .when_some(update, gpui_kit::ParentElement::child)
            .when_some(self.banner.clone(), |this, banner| {
                this.child(
                    h_flex()
                        .gap_3()
                        .items_start()
                        .child(
                            Alert::error("error-banner", banner.message)
                                .title(banner.title)
                                .flex_1(),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("copy-banner-diagnostics")
                                        .outline()
                                        .small()
                                        .icon(IconName::Copy)
                                        .label("Copy diagnostics")
                                        .tooltip(
                                            "Copy device state, error, and recent HID hex trace",
                                        )
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.copy_diagnostics(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("dismiss-banner")
                                        .ghost()
                                        .small()
                                        .label("Dismiss")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.dismiss_banner(cx);
                                        })),
                                ),
                        ),
                )
            })
    }

    fn render_workspace(
        &self,
        workspace_width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let background = cx.theme().background;
        let notices = self.render_notices(cx);
        let body = match self.route {
            Route::GameProfiles => {
                block(game_profiles_view::render(self, workspace_width, cx)).into_any_element()
            }
            Route::Settings => block(settings_view::render(self, cx)).into_any_element(),
            Route::Device => match self.selected_device() {
                Some(device) => {
                    block(self.render_device(device, workspace_width, cx)).into_any_element()
                }
                None if !self.has_loaded => loading_state(cx.theme()).into_any_element(),
                None => self.render_empty_state(cx).into_any_element(),
            },
        };
        let content = v_flex()
            .px(dp(24.))
            .pt(dp(18.))
            .pb(dp(16.))
            .gap(dp(12.))
            .when(
                self.config_error.is_some()
                    || self.banner.is_some()
                    || self.update_available().is_some(),
                |this| this.child(notices),
            )
            .child(body);
        self.smooth_scroll.wrap(
            ScrollIds {
                root: "workspace",
                viewport: "workspace-viewport",
                scrollbar: "workspace-scrollbar",
            },
            content,
            background,
            cx,
        )
    }

    fn render_device(
        &self,
        device: &DeviceSnapshot,
        workspace_width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let header = self.render_device_header(device, cx);

        if device.is_loading {
            return v_flex()
                .gap(dp(12.))
                .child(header)
                .child(device_loading_state(&device.info.model_name, cx.theme()));
        }
        // With nothing read there are no editors to show, only what went wrong.
        if let Some(failure) = device.failed_read() {
            let id = ElementId::Name(format!("device-unread-{}", device.id()).into());
            let message = format!("{}. Wake or reconnect it, then refresh.", failure.message);
            return v_flex()
                .gap(dp(12.))
                .child(header)
                .child(Alert::warning(id, message).title("Couldn’t read this device’s settings"));
        }
        v_flex()
            .gap(dp(12.))
            .child(header)
            .children(profile_bar::render(self, device, cx))
            .children(device.warnings.iter().map(|warning| {
                let id = ElementId::Name(
                    format!("device-warning-{}-{}", device.id(), warning.capability).into(),
                );
                Alert::warning(id, warning.message.clone())
                    .title(format!("{} partly loaded", warning.capability))
            }))
            .child(self.render_tabs(device, workspace_width, cx))
    }

    /// Device name, read-only facts as chips, and device-wide actions.
    fn render_device_header(
        &self,
        device: &DeviceSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let info = &device.info;
        let battery = device
            .capabilities
            .has_battery()
            .then_some(device.battery)
            .flatten();
        let chips = h_flex()
            .gap(dp(6.))
            .flex_wrap()
            .min_w_0()
            .child(chip(cx).child(info.vendor.to_string()))
            .child(
                chip(cx)
                    .child(connection_icon(info.connection).size(dp(13.)))
                    .child(info.connection.to_string()),
            )
            .when_some(battery, |this, battery| {
                let muted = cx.theme().muted_foreground;
                this.child(
                    chip(cx)
                        .when_some(battery.percentage, |this, pct| {
                            this.child(battery_glyph(pct, muted))
                        })
                        .child(battery_label(battery)),
                )
            })
            .when_some(info.firmware_version.clone(), |this, firmware| {
                this.child(
                    chip(cx)
                        .child(Icon::new(IconName::Cpu).size(dp(13.)))
                        .child(format!("Firmware {firmware}")),
                )
            })
            // USB ids help when debugging a driver; release builds leave them out.
            .when(self.show_dev_tools, |this| {
                this.child(
                    chip(cx)
                        .id("device-vid-pid")
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(format!("{:04X}:{:04X}", info.vid, info.pid))
                        .tooltip(|window, cx| {
                            Tooltip::new("USB vendor and product ID").build(window, cx)
                        })
                        .test_support(),
                )
            })
            .when(device.is_preview && !device.is_loading, |this| {
                this.child(
                    Tag::secondary()
                        .small()
                        .child("Dry-run preview, device unchanged"),
                )
            });

        let tools = (!device.is_loading && device.failed_read().is_none())
            .then(|| profile_bar::render_header_tools(self, device, cx))
            .flatten();
        h_flex()
            .gap(dp(14.))
            .min_h(dp(34.))
            .child(page_title(info.model_name.clone()))
            .child(chips.flex_1())
            .children(tools)
            .when(
                !device.is_loading
                    && device
                        .hall_effect
                        .as_ref()
                        .is_some_and(|he| he.capabilities.supports_calibration_status),
                |this| {
                    this.child(
                        Button::new("open-calibration")
                            .outline()
                            .icon(Icon::new(LucideIcon::LocateFixed))
                            .label("Calibrate…")
                            .disabled(self.is_busy())
                            .on_click(cx.listener(|this, _, window, cx| {
                                calibration::open(this, window, cx);
                            })),
                    )
                },
            )
    }

    fn render_tabs(
        &self,
        device: &DeviceSnapshot,
        workspace_width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let tabs = self.keyboard_tabs();
        if tabs.is_empty() {
            return v_flex();
        }
        let current = self.keyboard_tab();
        let selected_ix = tabs.iter().position(|t| *t == current).unwrap_or(0);
        let tab_list = tabs.clone();
        let bar = TabBar::new("keyboard-tabs")
            .underline()
            .selected_index(selected_ix)
            .children(tabs.iter().map(|tab| {
                // Without paired keys the first tab is only about triggers.
                let has_paired = device
                    .hall_effect
                    .as_ref()
                    .is_some_and(|he| he.capabilities.has_socd() || he.capabilities.has_dks());
                Tab::new().label(match tab {
                    KeyboardTab::Keybinds if device.capabilities.has_pointer() => "Buttons",
                    KeyboardTab::Triggers if !has_paired => "Triggers",
                    tab => tab.label(),
                })
            }))
            .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                if let Some(tab) = tab_list.get(*ix) {
                    this.set_keyboard_tab(*tab, cx);
                }
            }));
        let panel = match current {
            KeyboardTab::Sensor => pointer_panel::render(self, device, workspace_width, cx),
            KeyboardTab::Triggers => {
                hall_effect_panel::render(self, device, workspace_width, cx).into_any_element()
            }
            KeyboardTab::Keybinds => keymap_panel::render(self, device, workspace_width, cx),
            KeyboardTab::Lighting => rgb_panel::render(self, device, workspace_width, cx),
            KeyboardTab::Macros => macro_panel::render(self, device, workspace_width, cx),
            KeyboardTab::Advanced => {
                keyboard_config_panel::render(self, device, workspace_width, cx)
            }
        };
        v_flex()
            .gap_4()
            // A lone tab needs no bar.
            .when(tabs.len() > 1, |this| this.child(bar))
            .child(block(panel))
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        // Found but not opened is a different problem from nothing being connected.
        let (title, body): (SharedString, &str) = match self.unavailable_devices() {
            [] => (
                "No supported peripherals found".into(),
                "Connect a supported mouse or keyboard. Fully exit each vendor’s own software, including tray icons, then refresh.",
            ),
            [device] => (
                format!("Couldn’t open {}", device.name).into(),
                "It may be asleep or in use by another app. Wake it, or fully exit the vendor’s own software, including its tray icon. AgnoPeriph keeps trying.",
            ),
            _ => (
                "Couldn’t open your peripherals".into(),
                "They may be asleep or in use by another app. Wake them, or fully exit each vendor’s own software, including tray icons. AgnoPeriph keeps trying.",
            ),
        };
        v_flex()
            .id("empty-state")
            .flex_1()
            .items_center()
            .justify_center()
            .py_16()
            .gap_3()
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                div()
                    .max_w_96()
                    .text_sm()
                    .text_center()
                    .text_color(theme.muted_foreground)
                    .child(body),
            )
            .child(
                Button::new("empty-refresh")
                    .outline()
                    .icon(IconName::RefreshCw)
                    .label("Refresh")
                    .loading(self.is_loading)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
    }
}

/// Embedded AgnoPeriph brand mark (`64×64` PNG), compiled into the binary so standalone
/// executables render the header icon quickly regardless of working directory.
static LOGO_IMAGE: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../assets/logo_64.png").to_vec(),
    ))
});

/// The header's brand mark.
fn logo_mark(theme: &Theme) -> AnyElement {
    img(LOGO_IMAGE.clone())
        .id("app-logo")
        .size_5()
        .rounded(theme.radius)
        .into_any_element()
}

fn device_count_label(count: usize) -> String {
    match count {
        0 => "No devices".to_owned(),
        1 => "1 device".to_owned(),
        n => format!("{n} devices"),
    }
}

fn loading_state(theme: &Theme) -> impl IntoElement + use<> {
    h_flex()
        .py_16()
        .gap_2()
        .justify_center()
        .text_sm()
        .text_color(theme.muted_foreground)
        .child(Spinner::new().small())
        .child("Looking for peripherals…")
}

/// Stands in for a device's editors until its full read finishes.
fn device_loading_state(name: &str, theme: &Theme) -> impl IntoElement + use<> {
    v_flex()
        .id("device-loading")
        .py_16()
        .gap_2()
        .items_center()
        .text_sm()
        .child(
            h_flex()
                .gap_2()
                .child(Spinner::new().small())
                .child(format!("Reading settings from {name}…")),
        )
        .child(muted_note(
            "Its controls appear once everything has been read.",
            theme,
        ))
        .test_support()
}

impl Render for AgnoPeriphApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let background = theme.background;
        let foreground = theme.foreground;
        if self.controls.is_none() {
            return v_flex()
                .id("app-root")
                .size_full()
                .bg(background)
                .text_color(foreground);
        }
        // Inner width of the workspace pane: the viewport less the sidebar and side padding.
        let viewport_w: f32 = window.viewport_size().width.into();
        let rem = f32::from(window.rem_size()) / 16.0;
        let workspace_width = (viewport_w - (264.0 + 48.0) * rem).max(320.0);
        let header = self.render_header(cx);
        let sidebar = sidebar::render(self, cx);
        let workspace = self.render_workspace(workspace_width, cx);
        let dirty_bar = (self.route == Route::Device && self.has_dirty_bar())
            .then(|| crate::dirty_bar::render(self, cx));
        let root = v_flex()
            .id("app-root")
            .key_context(crate::shortcuts::CONTEXT)
            .track_focus(&self.focus_handle);
        crate::dirty_bar::bind_actions(root, cx)
            .size_full()
            .bg(background)
            .text_color(foreground)
            .text_size(dp(13.5))
            .line_height(relative(1.4))
            .child(header)
            .child(
                h_flex()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .child(sidebar)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(workspace)
                            .children(dirty_bar),
                    ),
            )
            .when(self.show_dev_tools && self.is_inspector_open, |this| {
                this.child(inspector_drawer::render(self, cx))
            })
    }
}

pub(crate) fn muted_note(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_xs()
        .text_color(theme.muted_foreground)
        .child(text.into())
}

/// Formats hundredths of a millimetre as `0.00`.
pub(crate) fn mm(value: TravelHundredthsMm) -> String {
    let raw = value.as_hundredths();
    format!("{}.{:02}", raw / 100, raw % 100)
}

#[cfg(test)]
mod tests {
    // Not `super::*`: it would bring in GPUI's `test` attribute and shadow the standard one.
    use super::{BTreeMap, DeviceId, JobOrigin, VecDeque, WriteJob, next_startable};

    fn read(_: &DeviceId) -> bool {
        false
    }

    #[test]
    fn each_device_runs_its_own_jobs_one_at_a_time_and_in_order() {
        let job = |device: &str| WriteJob {
            device: DeviceId::new(device),
            changes: Vec::new(),
            origin: JobOrigin::CalibrationPoll,
        };
        let mut queue = VecDeque::from([job("a"), job("a"), job("b")]);
        let mut in_flight = BTreeMap::new();
        let mut start = |queue: &mut VecDeque<WriteJob>| {
            let job = queue.remove(next_startable(queue, &in_flight, read)?)?;
            in_flight.insert(job.device.clone(), job.origin);
            Some(job.device)
        };

        assert_eq!(start(&mut queue), Some(DeviceId::new("a")));
        // "b" passes the second job for the busy "a".
        assert_eq!(start(&mut queue), Some(DeviceId::new("b")));
        assert_eq!(start(&mut queue), None);
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn jobs_for_a_device_still_loading_wait_without_blocking_others() {
        let job = |device: &str| WriteJob {
            device: DeviceId::new(device),
            changes: Vec::new(),
            origin: JobOrigin::CalibrationPoll,
        };
        let queue = VecDeque::from([job("a"), job("b")]);
        let is_loading = |device: &DeviceId| *device == DeviceId::new("a");

        assert_eq!(
            next_startable(&queue, &BTreeMap::new(), is_loading),
            Some(1)
        );
    }
}
