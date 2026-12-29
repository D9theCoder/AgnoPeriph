//! `agnoperiph-cli` — Headless HID enumeration, read-only probing, and safe-by-default CLI.

#![forbid(unsafe_code)]

mod profile_file;
mod settings;

use std::path::PathBuf;
use std::sync::Arc;

use agnoperiph_core::{
    BatteryStatus, ButtonBinding, ButtonSnapshot, DebounceMs, DeviceInfo, DeviceRegistry, DpiStage,
    DpiValue, HallEffectSnapshot, KeyIndex, KeymapSnapshot, LiftOffDistance, MacroSlot, Peripheral,
    PointerSnapshot, PollingRateHz, ProfileSlot, ProfileSnapshot, RapidTriggerConfig, RgbSnapshot,
    TravelHundredthsMm,
};
use agnoperiph_driver_asus::AsusDevice;
use agnoperiph_driver_atk::AtkDevice;
use agnoperiph_driver_compx::CompxDevice;
use agnoperiph_driver_endgame_gear::EndgameGearDevice;
use agnoperiph_driver_finalmouse::FinalmouseDevice;
use agnoperiph_driver_hyperx::HyperxDevice;
use agnoperiph_driver_lamzu::LamzuAtlantisDevice;
use agnoperiph_driver_logitech::LogitechHidppDevice;
use agnoperiph_driver_mchose::MchoseDevice;
use agnoperiph_driver_pulsar::PulsarDevice;
use agnoperiph_driver_pulsar::xs1::PulsarXs1Device;
use agnoperiph_driver_razer::RazerDevice;
use agnoperiph_driver_vaxee::VaxeeDevice;
use agnoperiph_driver_via::ViaKeyboardDevice;
use agnoperiph_driver_wlmouse::WLmouseDevice;
use agnoperiph_driver_wooting::WootingDevice;
use agnoperiph_driver_xvi::XviDevice;
use agnoperiph_transport::{
    HidDeviceDescriptor, HidEnumerator, HidTransport, HidapiEnumerator, NoOpPacketSink, PacketSink,
    TracingPacketSink,
};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde::Serialize;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "agnoperiph-cli",
    version,
    about = "Headless USB HID inspector and peripheral CLI for AgnoPeriph"
)]
struct Cli {
    /// Suppress outgoing HID write commands while still validating and logging packets.
    #[arg(long, global = true, default_value_t = false)]
    dry_run: bool,

    /// Emit hexadecimal wire packet traces to stderr.
    #[arg(long, global = true, default_value_t = false)]
    trace_hex: bool,

    /// Emit machine-readable JSON output.
    #[arg(long, global = true, default_value_t = false)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Enumerate connected Windows HID interfaces (VID, PID, Usage Page, Usage ID, Interface #).
    List {
        /// Filter by USB Vendor ID (hex with optional 0x prefix, e.g. 0x046D or 046d).
        #[arg(long, value_parser = parse_u16_hex)]
        vid: Option<u16>,

        /// Filter by USB Product ID (hex with optional 0x prefix).
        #[arg(long, value_parser = parse_u16_hex)]
        pid: Option<u16>,

        /// Show only vendor-defined HID Usage Pages (>= 0xFF00), which typically host control protocols.
        #[arg(long, default_value_t = false)]
        vendor_pages_only: bool,

        /// Include full Windows HID device paths in table output.
        #[arg(long, default_value_t = false)]
        show_path: bool,
    },

    /// Perform read-only driver matching and status probing against connected peripherals.
    Probe {
        /// Optional USB Vendor ID filter (hex).
        #[arg(long, value_parser = parse_u16_hex)]
        vid: Option<u16>,

        /// Optional USB Product ID filter (hex).
        #[arg(long, value_parser = parse_u16_hex)]
        pid: Option<u16>,
    },

    /// Apply a validated runtime configuration write to a matched peripheral (use --dry-run first!).
    Set {
        /// Target USB Vendor ID (hex, e.g. 0x046D or 0x3554).
        #[arg(long, value_parser = parse_u16_hex)]
        vid: u16,

        /// Target USB Product ID (hex).
        #[arg(long, value_parser = parse_u16_hex)]
        pid: u16,

        /// Set active DPI value (validated against device bounds & step).
        #[arg(long)]
        dpi: Option<u32>,

        /// Set polling rate in Hz (125, 250, 500, 1000, 2000, 4000, 8000).
        #[arg(long)]
        polling_rate: Option<u16>,

        /// Set lift-off distance in tenths of mm (e.g., 10 = 1.0 mm, 20 = 2.0 mm).
        #[arg(long)]
        lod_tenths_mm: Option<u8>,

        /// Set switch debounce time in milliseconds.
        #[arg(long)]
        debounce_ms: Option<u8>,

        /// Enable or disable sensor Motion Sync.
        #[arg(long)]
        motion_sync: Option<bool>,

        /// Enable or disable sensor angle snapping.
        #[arg(long)]
        angle_snapping: Option<bool>,

        /// Enable or disable sensor ripple control.
        #[arg(long)]
        ripple_control: Option<bool>,

        /// Set the idle time before the mouse sleeps, in seconds (0 = never).
        #[arg(long)]
        sleep_s: Option<u16>,

        /// Rotate the sensor by whole degrees (negative turns left).
        #[arg(long, allow_hyphen_values = true)]
        angle_deg: Option<i8>,

        /// Assign a mouse button as <button>=<action>, for example back=disabled or
        /// forward=key:ctrl+c (repeatable).
        #[arg(long = "button", value_parser = settings::parse_button, value_name = "BUTTON=ACTION")]
        buttons: Vec<ButtonBinding>,

        /// Select onboard profile slot (zero-based index).
        #[arg(long)]
        profile_slot: Option<u8>,

        /// Set global Hall Effect actuation point in hundredths of mm (e.g., 150 = 1.50 mm).
        #[arg(long)]
        actuation_hundredths_mm: Option<u16>,

        /// Optional single key index (row * 16 + col) for per-key actuation or Rapid Trigger.
        #[arg(long)]
        key_index: Option<u16>,

        /// Enable/disable Rapid Trigger on `--key-index` (requires `--rt-press` and `--rt-release`).
        #[arg(long)]
        rapid_trigger: Option<bool>,

        /// Rapid Trigger press sensitivity in hundredths of mm (e.g., 20 = 0.20 mm).
        #[arg(long)]
        rt_press_hundredths_mm: Option<u16>,

        /// Rapid Trigger release sensitivity in hundredths of mm (e.g., 20 = 0.20 mm).
        #[arg(long)]
        rt_release_hundredths_mm: Option<u16>,
    },

    /// Change the lighting of a peripheral (use --dry-run first!).
    Rgb {
        #[command(flatten)]
        target: Target,

        #[command(flatten)]
        args: settings::RgbArgs,
    },

    /// Show the key bindings of one layer, or change some of them (use --dry-run first!).
    Keymap {
        #[command(flatten)]
        target: Target,

        #[command(flatten)]
        args: settings::KeymapArgs,
    },

    /// Save every setting of a peripheral as a profile file that the app can import.
    Export {
        #[command(flatten)]
        target: Target,

        /// Profile name stored in the file. The default is the model name.
        #[arg(long)]
        name: Option<String>,

        /// File to write. Without it, the JSON goes to standard output.
        #[arg(long, short)]
        output: Option<PathBuf>,
    },

    /// Write a profile file to a peripheral (use --dry-run first!).
    Import {
        #[command(flatten)]
        target: Target,

        /// Profile file from the app or from `export`.
        file: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, clap::Args)]
struct Target {
    /// Target USB Vendor ID (hex, e.g. 0x046D or 0x3554).
    #[arg(long, value_parser = parse_u16_hex)]
    vid: u16,

    /// Target USB Product ID (hex).
    #[arg(long, value_parser = parse_u16_hex)]
    pid: u16,
}

#[derive(Debug, Serialize)]
struct ProbedDeviceReport {
    driver_id: String,
    info: DeviceInfo,
    battery: Option<BatteryStatus>,
    pointer: Option<PointerSnapshot>,
    buttons: Option<ButtonSnapshot>,
    hall_effect: Option<HallEffectSnapshot>,
    keymap: Option<KeymapSnapshot>,
    macros: Option<Vec<MacroSlot>>,
    rgb: Option<RgbSnapshot>,
    profiles: Option<ProfileSnapshot>,
    warnings: Vec<String>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    init_tracing(cli.trace_hex);

    let sink: Arc<dyn PacketSink> = if cli.trace_hex {
        Arc::new(TracingPacketSink)
    } else {
        Arc::new(NoOpPacketSink)
    };

    match cli.command {
        Command::List {
            vid,
            pid,
            vendor_pages_only,
            show_path,
        } => run_list(vid, pid, vendor_pages_only, show_path, cli.json),
        Command::Probe { vid, pid } => run_probe(vid, pid, cli.dry_run, cli.json, &sink),
        Command::Set {
            vid,
            pid,
            dpi,
            polling_rate,
            lod_tenths_mm,
            debounce_ms,
            motion_sync,
            angle_snapping,
            ripple_control,
            sleep_s,
            angle_deg,
            buttons,
            profile_slot,
            actuation_hundredths_mm,
            key_index,
            rapid_trigger,
            rt_press_hundredths_mm,
            rt_release_hundredths_mm,
        } => run_set(
            Target { vid, pid },
            &SetParams {
                dpi,
                polling_rate,
                lod_tenths_mm,
                debounce_ms,
                motion_sync,
                angle_snapping,
                ripple_control,
                sleep_s,
                angle_deg,
                buttons,
                profile_slot,
                actuation_hundredths_mm,
                key_index,
                rapid_trigger,
                rt_press_hundredths_mm,
                rt_release_hundredths_mm,
            },
            cli.dry_run,
            &sink,
        ),
        Command::Rgb { target, args } => {
            let mut peripheral = open_target(target, cli.dry_run, &sink)?;
            args.apply(peripheral.as_mut(), cli.dry_run)
        }
        Command::Keymap { target, args } => {
            let mut peripheral = open_target(target, cli.dry_run, &sink)?;
            args.apply(peripheral.as_mut(), cli.dry_run)
        }
        Command::Export {
            target,
            name,
            output,
        } => {
            let mut peripheral = open_target(target, cli.dry_run, &sink)?;
            profile_file::export(peripheral.as_mut(), name.as_deref(), output.as_deref())
        }
        Command::Import { target, file } => {
            let profile = profile_file::read(&file)?;
            let mut peripheral = open_target(target, cli.dry_run, &sink)?;
            let written = profile_file::import(peripheral.as_mut(), &profile, cli.dry_run)?;
            if written.is_empty() {
                bail!("nothing in this file applies to the device");
            }
            println!("Imported {} (dry_run={}).", written.join(", "), cli.dry_run);
            Ok(())
        }
    }
}

struct SetParams {
    dpi: Option<u32>,
    polling_rate: Option<u16>,
    lod_tenths_mm: Option<u8>,
    debounce_ms: Option<u8>,
    motion_sync: Option<bool>,
    angle_snapping: Option<bool>,
    ripple_control: Option<bool>,
    sleep_s: Option<u16>,
    angle_deg: Option<i8>,
    buttons: Vec<ButtonBinding>,
    profile_slot: Option<u8>,
    actuation_hundredths_mm: Option<u16>,
    key_index: Option<u16>,
    rapid_trigger: Option<bool>,
    rt_press_hundredths_mm: Option<u16>,
    rt_release_hundredths_mm: Option<u16>,
}

fn build_registry() -> DeviceRegistry {
    let mut registry = DeviceRegistry::new();
    registry.register_driver(agnoperiph_driver_logitech::driver_descriptor());
    registry.register_driver(agnoperiph_driver_lamzu::driver_descriptor());
    registry.register_driver(agnoperiph_driver_atk::driver_descriptor());
    registry.register_driver(agnoperiph_driver_mchose::driver_descriptor());
    registry.register_driver(agnoperiph_driver_razer::driver_descriptor());
    registry.register_driver(agnoperiph_driver_pulsar::driver_descriptor());
    registry.register_driver(agnoperiph_driver_finalmouse::driver_descriptor());
    registry.register_driver(agnoperiph_driver_wlmouse::driver_descriptor());
    registry.register_driver(agnoperiph_driver_endgame_gear::driver_descriptor());
    registry.register_driver(agnoperiph_driver_wooting::driver_descriptor());
    registry.register_driver(agnoperiph_driver_via::driver_descriptor());
    registry.register_driver(agnoperiph_driver_pulsar::xs1::driver_descriptor());
    registry.register_driver(agnoperiph_driver_compx::driver_descriptor());
    registry.register_driver(agnoperiph_driver_xvi::driver_descriptor());
    registry.register_driver(agnoperiph_driver_asus::driver_descriptor());
    registry.register_driver(agnoperiph_driver_hyperx::driver_descriptor());
    registry.register_driver(agnoperiph_driver_vaxee::driver_descriptor());
    registry
}

fn init_tracing(trace_hex: bool) {
    let default_level = if trace_hex { "info" } else { "warn" };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(true)
        .try_init();
}

fn run_list(
    vid_filter: Option<u16>,
    pid_filter: Option<u16>,
    vendor_pages_only: bool,
    show_path: bool,
    as_json: bool,
) -> Result<()> {
    let enumerator = HidapiEnumerator::new();
    let mut devices = enumerator
        .enumerate()
        .context("failed to enumerate Windows HID interfaces")?;

    devices.retain(|dev| {
        vid_filter.is_none_or(|v| dev.vid == v)
            && pid_filter.is_none_or(|p| dev.pid == p)
            && (!vendor_pages_only || dev.is_vendor_usage_page())
    });

    if as_json {
        println!("{}", serde_json::to_string_pretty(&devices)?);
        return Ok(());
    }

    if devices.is_empty() {
        println!("No matching HID interfaces found.");
        return Ok(());
    }

    println!(
        "{:<6} {:<6} {:<8} {:<8} {:<4} {:<9} {:<20} {:<30} {:<16}",
        "VID", "PID", "USAGE_PG", "USAGE_ID", "IF#", "BUS", "MANUFACTURER", "PRODUCT", "SERIAL"
    );
    println!("{}", "-".repeat(115));

    for dev in &devices {
        let vendor_marker = if dev.is_vendor_usage_page() { "*" } else { " " };
        let mfr = truncate(dev.manufacturer.as_deref().unwrap_or("-"), 20);
        let prod = truncate(dev.product.as_deref().unwrap_or("-"), 30);
        let serial = truncate(dev.serial_number.as_deref().unwrap_or("-"), 16);

        println!(
            "0x{:04X} 0x{:04X} 0x{:04X}{vendor_marker} 0x{:04X}   {:<4} {:<9} {:<20} {:<30} {:<16}",
            dev.vid,
            dev.pid,
            dev.usage_page,
            dev.usage_id,
            dev.interface_number,
            dev.bus_type,
            mfr,
            prod,
            serial,
        );
        if show_path {
            println!("       path: {}", dev.path);
        }
    }

    let vendor_count = devices.iter().filter(|d| d.is_vendor_usage_page()).count();
    println!(
        "\nTotal: {} HID interface(s) ({} with vendor-defined Usage Page >= 0xFF00 marked with '*').",
        devices.len(),
        vendor_count
    );

    Ok(())
}

/// Thin wrapper allowing `Box<dyn HidTransport>` to satisfy `T: HidTransport`.
struct BoxedTransport(Box<dyn HidTransport>);

impl HidTransport for BoxedTransport {
    fn descriptor(&self) -> &HidDeviceDescriptor {
        self.0.descriptor()
    }

    fn send_output_report(
        &mut self,
        report: &[u8],
    ) -> agnoperiph_transport::TransportResult<usize> {
        self.0.send_output_report(report)
    }

    fn read_input_report(
        &mut self,
        buf: &mut [u8],
        timeout: std::time::Duration,
    ) -> agnoperiph_transport::TransportResult<usize> {
        self.0.read_input_report(buf, timeout)
    }

    fn drain_input_reports(&mut self) -> agnoperiph_transport::TransportResult<usize> {
        self.0.drain_input_reports()
    }

    fn send_feature_report(&mut self, report: &[u8]) -> agnoperiph_transport::TransportResult<()> {
        self.0.send_feature_report(report)
    }

    fn get_feature_report(
        &mut self,
        buf: &mut [u8],
    ) -> agnoperiph_transport::TransportResult<usize> {
        self.0.get_feature_report(buf)
    }
}

fn open_matched_driver(
    driver_id: &str,
    transport: Box<dyn HidTransport>,
    dry_run: bool,
    sink: Arc<dyn PacketSink>,
) -> Result<Box<dyn Peripheral>> {
    let wrapped = BoxedTransport(transport);
    match driver_id {
        "logitech-hidpp" => {
            let dev = LogitechHidppDevice::open(wrapped, None, dry_run, Some(sink))
                .context("failed to probe Logitech HID++ device")?;
            Ok(Box::new(dev))
        }
        "lamzu-atlantis" => {
            let dev = LamzuAtlantisDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe Lamzu Atlantis device")?;
            Ok(Box::new(dev))
        }
        "atk-rs7" => {
            let dev = AtkDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe ATK / VGN / VXE peripheral")?;
            Ok(Box::new(dev))
        }
        "mchose-hid" => {
            let dev = MchoseDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe MCHOSE mouse")?;
            Ok(Box::new(dev))
        }
        "razer-hid" => {
            let dev = RazerDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe Razer HID peripheral")?;
            Ok(Box::new(dev))
        }
        "pulsar-hid" => {
            let dev = PulsarDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe Pulsar mouse")?;
            Ok(Box::new(dev))
        }
        "finalmouse-hid" => {
            let dev = FinalmouseDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe Finalmouse peripheral")?;
            Ok(Box::new(dev))
        }
        "wlmouse-hid" => {
            let dev = WLmouseDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe WLmouse peripheral")?;
            Ok(Box::new(dev))
        }
        "endgame-gear-hid" => {
            let dev = EndgameGearDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe Endgame Gear mouse")?;
            Ok(Box::new(dev))
        }
        "wooting-he" => {
            let dev = WootingDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe Wooting Hall Effect keyboard")?;
            Ok(Box::new(dev))
        }
        "qmk-via" => {
            let dev = ViaKeyboardDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe QMK/VIA keyboard")?;
            Ok(Box::new(dev))
        }
        agnoperiph_driver_asus::DRIVER_ID => {
            let dev = AsusDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe ASUS mouse")?;
            Ok(Box::new(dev))
        }
        agnoperiph_driver_compx::DRIVER_ID => {
            let dev = CompxDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe CompX mouse")?;
            Ok(Box::new(dev))
        }
        agnoperiph_driver_hyperx::DRIVER_ID => {
            let dev = HyperxDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe HyperX mouse")?;
            Ok(Box::new(dev))
        }
        agnoperiph_driver_vaxee::DRIVER_ID => {
            let dev = VaxeeDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe VAXEE mouse")?;
            Ok(Box::new(dev))
        }
        agnoperiph_driver_xvi::DRIVER_ID => {
            let dev = XviDevice::open(wrapped, dry_run, Some(sink))
                .context("failed to probe XVI mouse")?;
            Ok(Box::new(dev))
        }
        agnoperiph_driver_pulsar::xs1::DRIVER_ID => {
            let dev = PulsarXs1Device::open(wrapped, dry_run, Some(sink))
                .context("failed to probe Pulsar XS-1 mouse")?;
            Ok(Box::new(dev))
        }
        other => bail!("unsupported driver id '{other}'"),
    }
}

fn run_probe(
    vid_filter: Option<u16>,
    pid_filter: Option<u16>,
    dry_run: bool,
    as_json: bool,
    sink: &Arc<dyn PacketSink>,
) -> Result<()> {
    if !as_json {
        eprintln!(
            "Reminder: Fully exit official vendor apps (G Hub, Razer Synapse, ATK HUB, Lamzu, Pulsar, Wootility, etc., including tray icons) before live HID probing."
        );
    }

    let enumerator = HidapiEnumerator::new();
    let mut devices = enumerator
        .enumerate()
        .context("failed to enumerate Windows HID interfaces")?;
    devices.retain(|dev| {
        vid_filter.is_none_or(|v| dev.vid == v) && pid_filter.is_none_or(|p| dev.pid == p)
    });

    let registry = build_registry();
    let mut reports = Vec::new();
    let mut skipped_errors = Vec::new();

    for desc in &devices {
        let Some(matched) = registry.match_interface(&desc.to_match_descriptor()) else {
            continue;
        };
        let transport = match enumerator.open_path(desc) {
            Ok(t) => t,
            Err(err) => {
                skipped_errors.push(format!(
                    "{} ({}): {err}",
                    desc.short_id(),
                    matched.driver_id
                ));
                continue;
            }
        };

        let mut peripheral =
            match open_matched_driver(&matched.driver_id, transport, dry_run, sink.clone()) {
                Ok(p) => p,
                Err(err) => {
                    skipped_errors.push(format!(
                        "{} ({}): {err}",
                        desc.short_id(),
                        matched.driver_id
                    ));
                    continue;
                }
            };

        reports.push(collect_probe_report(matched.driver_id, peripheral.as_mut()));
    }

    if as_json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
        return Ok(());
    }

    print_probe_reports(&reports, &skipped_errors, devices.len(), dry_run);
    Ok(())
}

fn collect_probe_report(driver_id: String, peripheral: &mut dyn Peripheral) -> ProbedDeviceReport {
    let mut warnings = Vec::new();
    let battery = peripheral
        .as_battery_mut()
        .and_then(|b| match b.read_battery() {
            Ok(status) => Some(status),
            Err(err) => {
                warnings.push(format!("battery: {err}"));
                None
            }
        });
    let pointer = peripheral
        .as_pointer_mut()
        .and_then(|p| match p.read_pointer_state() {
            Ok(snap) => Some(snap),
            Err(err) => {
                warnings.push(format!("pointer: {err}"));
                None
            }
        });
    let buttons = peripheral
        .as_buttons_mut()
        .and_then(|b| match b.read_buttons() {
            Ok(snap) => Some(snap),
            Err(err) => {
                warnings.push(format!("buttons: {err}"));
                None
            }
        });
    let hall_effect =
        peripheral
            .as_hall_effect_mut()
            .and_then(|he| match he.read_hall_effect_state() {
                Ok(snap) => Some(snap),
                Err(err) => {
                    warnings.push(format!("hall_effect: {err}"));
                    None
                }
            });
    let keymap = peripheral
        .as_keymap_mut()
        .and_then(|km| match km.read_keymap() {
            Ok(snap) => Some(snap),
            Err(err) => {
                warnings.push(format!("keymap: {err}"));
                None
            }
        });
    let macros = peripheral
        .as_macros_mut()
        .and_then(|mc| match mc.read_macros() {
            Ok(slots) => Some(slots),
            Err(err) => {
                warnings.push(format!("macros: {err}"));
                None
            }
        });
    let rgb = peripheral
        .as_rgb_mut()
        .and_then(|r| match r.read_rgb_state() {
            Ok(snap) => Some(snap),
            Err(err) => {
                warnings.push(format!("rgb: {err}"));
                None
            }
        });
    let profiles = peripheral
        .as_profiles_mut()
        .and_then(|pr| match pr.read_profile_state() {
            Ok(snap) => Some(snap),
            Err(err) => {
                warnings.push(format!("profiles: {err}"));
                None
            }
        });

    ProbedDeviceReport {
        driver_id,
        info: peripheral.info().clone(),
        battery,
        pointer,
        buttons,
        hall_effect,
        keymap,
        macros,
        rgb,
        profiles,
        warnings,
    }
}

fn print_probe_reports(
    reports: &[ProbedDeviceReport],
    skipped_errors: &[String],
    total_interfaces: usize,
    dry_run: bool,
) {
    println!(
        "Probed {} matched device(s) across {total_interfaces} enumerated HID interface(s) (dry_run={dry_run}).",
        reports.len()
    );

    for report in reports {
        print_single_probe_report(report);
    }

    if !skipped_errors.is_empty() {
        println!(
            "\nUnanswered / non-matching collections ({}):",
            skipped_errors.len()
        );
        for err in skipped_errors {
            println!("  - {err}");
        }
    }
}

fn print_single_probe_report(report: &ProbedDeviceReport) {
    println!(
        "\n[{}] {} ({:04X}:{:04X}, {})",
        report.driver_id,
        report.info.model_name,
        report.info.vid,
        report.info.pid,
        report.info.connection
    );
    if let Some(fw) = &report.info.firmware_version {
        println!("  Firmware : {fw}");
    }
    if let Some(batt) = &report.battery {
        println!(
            "  Battery  : {}% ({}, voltage={:?} mV)",
            batt.percentage
                .map_or_else(|| "?".to_owned(), |p| p.to_string()),
            batt.state,
            batt.voltage_mv
        );
    }
    if let Some(ptr) = &report.pointer {
        let dpis: Vec<String> = ptr.dpi_stages.iter().map(|s| s.x.to_string()).collect();
        println!(
            "  Pointer  : polling={}, active_stage={}, stages=[{}]",
            ptr.polling_rate,
            ptr.active_dpi_stage,
            dpis.join(", ")
        );
        if ptr.lod.is_some() || ptr.debounce_ms.is_some() || ptr.motion_sync.is_some() {
            println!(
                "  Sensor   : lod={:?}, debounce={:?}, motion_sync={:?}",
                ptr.lod, ptr.debounce_ms, ptr.motion_sync
            );
        }
    }
    if let Some(ptr) = &report.pointer
        && (ptr.sleep_timeout_s.is_some() || ptr.angle_tuning_deg.is_some())
    {
        println!(
            "  Idle     : sleep={:?} s, angle={:?} deg",
            ptr.sleep_timeout_s, ptr.angle_tuning_deg
        );
    }
    if let Some(buttons) = &report.buttons {
        let bindings: Vec<String> = buttons
            .bindings
            .iter()
            .map(|b| format!("{}={}", b.button.slug(), b.action))
            .collect();
        println!("  Buttons  : {}", bindings.join(", "));
    }
    if let Some(he) = &report.hall_effect {
        print_hall_effect_summary(he);
    }
    if let Some(km) = &report.keymap {
        let total_bindings: usize = km.layers.iter().map(Vec::len).sum();
        println!(
            "  Keymap   : layers={}, active={}, bindings={}",
            km.layers.len(),
            km.active_layer,
            total_bindings
        );
    }
    if let Some(macros) = &report.macros {
        let used = macros.iter().filter(|m| !m.steps.is_empty()).count();
        println!("  Macros   : {used}/{} slot(s) programmed", macros.len());
    }
    if let Some(rgb) = &report.rgb {
        for zone in &rgb.zones {
            println!(
                "  RGB Z{}  : {:?} @ {}%",
                zone.zone.value(),
                zone.effect,
                zone.brightness.percent()
            );
        }
    }
    if let Some(prof) = &report.profiles {
        println!(
            "  Profiles : active={}, mode={}, slots={}",
            prof.active_slot,
            prof.mode,
            prof.profiles.len()
        );
    }
    for warn in &report.warnings {
        println!("  Warning  : {warn}");
    }
}

fn print_hall_effect_summary(he: &HallEffectSnapshot) {
    let min_act = he
        .keys
        .iter()
        .map(|k| k.actuation)
        .min()
        .unwrap_or(TravelHundredthsMm::from_hundredths(0));
    let max_act = he
        .keys
        .iter()
        .map(|k| k.actuation)
        .max()
        .unwrap_or(TravelHundredthsMm::from_hundredths(0));
    let rt_on = he
        .keys
        .iter()
        .filter(|k| k.rapid_trigger.is_enabled())
        .count();
    let dz = he
        .keys
        .first()
        .map_or((None, None), |k| (k.top_deadzone, k.bottom_deadzone));
    println!(
        "  HallEff  : keys={}, actuation={}..{}, rt_enabled={}/{}, socd_pairs={}, dks={}, calibration={:?}",
        he.keys.len(),
        min_act,
        max_act,
        rt_on,
        he.keys.len(),
        he.socd_pairs.len(),
        he.dks_bindings.len(),
        he.calibration
    );
    if dz.0.is_some() || dz.1.is_some() {
        println!("  Deadzone : top={:?}, bottom={:?}", dz.0, dz.1);
    }
}

/// Opens the first supported interface of the peripheral.
fn open_target(
    Target { vid, pid }: Target,
    dry_run: bool,
    sink: &Arc<dyn PacketSink>,
) -> Result<Box<dyn Peripheral>> {
    eprintln!(
        "Reminder: Fully exit official vendor apps (G Hub, Razer Synapse, ATK HUB, Lamzu, Pulsar, Wootility, etc.) before live HID access (dry_run={dry_run})."
    );

    let enumerator = HidapiEnumerator::new();
    let devices = enumerator
        .enumerate()
        .context("failed to enumerate Windows HID interfaces")?;
    let registry = build_registry();

    for desc in &devices {
        if desc.vid != vid || desc.pid != pid {
            continue;
        }
        let Some(matched) = registry.match_interface(&desc.to_match_descriptor()) else {
            continue;
        };
        if let Ok(transport) = enumerator.open_path(desc)
            && let Ok(peripheral) =
                open_matched_driver(&matched.driver_id, transport, dry_run, Arc::clone(sink))
        {
            return Ok(peripheral);
        }
    }
    bail!("no supported peripheral answered at VID=0x{vid:04X} PID=0x{pid:04X}")
}

fn run_set(
    target: Target,
    params: &SetParams,
    dry_run: bool,
    sink: &Arc<dyn PacketSink>,
) -> Result<()> {
    let mut peripheral = open_target(target, dry_run, sink)?;

    if let Some(dpi) = params.dpi {
        let ptr = peripheral
            .as_pointer_mut()
            .context("device does not expose PointerDevice capability")?;
        let stage = DpiStage::new(0, DpiValue::new(dpi)?);
        ptr.set_dpi_stages(&[stage], 0)?;
        println!("Applied DPI={dpi} (dry_run={dry_run}).");
    }

    if let Some(hz) = params.polling_rate {
        let ptr = peripheral
            .as_pointer_mut()
            .context("device does not expose PointerDevice capability")?;
        let rate = PollingRateHz::from_hz(hz)?;
        ptr.set_polling_rate(rate)?;
        println!("Applied polling_rate={rate} (dry_run={dry_run}).");
    }

    if let Some(lod) = params.lod_tenths_mm {
        let ptr = peripheral
            .as_pointer_mut()
            .context("device does not expose PointerDevice capability")?;
        ptr.set_lod(LiftOffDistance::TenthsMm(lod))?;
        println!(
            "Applied LOD={}.{} mm (dry_run={dry_run}).",
            lod / 10,
            lod % 10
        );
    }

    if let Some(ms) = params.debounce_ms {
        let ptr = peripheral
            .as_pointer_mut()
            .context("device does not expose PointerDevice capability")?;
        ptr.set_debounce_ms(DebounceMs::new(ms))?;
        println!("Applied debounce={ms} ms (dry_run={dry_run}).");
    }

    if let Some(enabled) = params.motion_sync {
        let ptr = peripheral
            .as_pointer_mut()
            .context("device does not expose PointerDevice capability")?;
        ptr.set_motion_sync(enabled)?;
        println!("Applied motion_sync={enabled} (dry_run={dry_run}).");
    }

    if let Some(enabled) = params.angle_snapping {
        let ptr = peripheral
            .as_pointer_mut()
            .context("device does not expose PointerDevice capability")?;
        ptr.set_angle_snapping(enabled)?;
        println!("Applied angle_snapping={enabled} (dry_run={dry_run}).");
    }

    if let Some(enabled) = params.ripple_control {
        let ptr = peripheral
            .as_pointer_mut()
            .context("device does not expose PointerDevice capability")?;
        ptr.set_ripple_control(enabled)?;
        println!("Applied ripple_control={enabled} (dry_run={dry_run}).");
    }

    if let Some(seconds) = params.sleep_s {
        let ptr = peripheral
            .as_pointer_mut()
            .context("device does not expose PointerDevice capability")?;
        ptr.set_sleep_timeout(seconds)?;
        println!("Applied sleep timer={seconds} s (dry_run={dry_run}).");
    }

    if let Some(degrees) = params.angle_deg {
        let ptr = peripheral
            .as_pointer_mut()
            .context("device does not expose PointerDevice capability")?;
        ptr.set_angle_tuning(degrees)?;
        println!("Applied angle={degrees} deg (dry_run={dry_run}).");
    }

    if !params.buttons.is_empty() {
        settings::apply_buttons(peripheral.as_mut(), &params.buttons, dry_run)?;
    }

    if let Some(slot) = params.profile_slot {
        let prof = peripheral
            .as_profiles_mut()
            .context("device does not expose ProfileManager capability")?;
        prof.set_active_profile(ProfileSlot::new(slot))?;
        println!("Applied active profile slot={slot} (dry_run={dry_run}).");
    }

    apply_hall_effect_set_params(peripheral.as_mut(), params, dry_run)
}

fn apply_hall_effect_set_params(
    peripheral: &mut dyn Peripheral,
    params: &SetParams,
    dry_run: bool,
) -> Result<()> {
    if let Some(hundredths) = params.actuation_hundredths_mm {
        let he = peripheral
            .as_hall_effect_mut()
            .context("device does not expose HallEffectKeyboard capability")?;
        let point = TravelHundredthsMm::from_hundredths(hundredths);
        if let Some(key_ix) = params.key_index {
            he.set_key_actuation(KeyIndex::new(key_ix), point)?;
            println!("Applied key[{key_ix}] actuation={point} (dry_run={dry_run}).");
        } else {
            he.set_global_actuation(point)?;
            println!("Applied global actuation={point} (dry_run={dry_run}).");
        }
    }

    if let Some(rt_enabled) = params.rapid_trigger {
        let he = peripheral
            .as_hall_effect_mut()
            .context("device does not expose HallEffectKeyboard capability")?;
        let key_ix = params
            .key_index
            .context("--rapid-trigger requires --key-index")?;
        let press =
            TravelHundredthsMm::from_hundredths(params.rt_press_hundredths_mm.unwrap_or(20));
        let release =
            TravelHundredthsMm::from_hundredths(params.rt_release_hundredths_mm.unwrap_or(20));
        he.set_rapid_trigger(
            KeyIndex::new(key_ix),
            RapidTriggerConfig::new(rt_enabled, rt_enabled, press, release),
        )?;
        println!(
            "Applied key[{key_ix}] rapid_trigger={rt_enabled} (press={press}, release={release}, dry_run={dry_run})."
        );
    }

    Ok(())
}

fn parse_u16_hex(input: &str) -> Result<u16, String> {
    let trimmed = input
        .trim()
        .strip_prefix("0x")
        .or_else(|| input.trim().strip_prefix("0X"))
        .unwrap_or_else(|| input.trim());
    u16::from_str_radix(trimmed, 16).map_err(|err| format!("invalid hex u16 '{input}': {err}"))
}

fn truncate(value: &str, max_chars: usize) -> String {
    let count = value.chars().count();
    if count <= max_chars {
        value.to_owned()
    } else if max_chars <= 1 {
        "…".to_owned()
    } else {
        let mut s: String = value.chars().take(max_chars - 1).collect();
        s.push('…');
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_ids_with_or_without_prefix() {
        assert_eq!(parse_u16_hex("0x046D").unwrap(), 0x046D);
        assert_eq!(parse_u16_hex("0X373b").unwrap(), 0x373B);
        assert_eq!(parse_u16_hex("ff01").unwrap(), 0xFF01);
        assert!(parse_u16_hex("ZZZZ").is_err());
    }

    #[test]
    fn truncates_strings_safely_on_char_boundaries() {
        assert_eq!(truncate("Logitech", 10), "Logitech");
        assert_eq!(truncate("Logitech G Pro X", 10), "Logitech …");
    }

    #[test]
    fn no_two_drivers_claim_the_same_interface_equally() {
        let registry = build_registry();
        let rules: Vec<_> = registry
            .drivers()
            .iter()
            .flat_map(|driver| {
                driver
                    .rules
                    .iter()
                    .map(move |rule| (&driver.driver_id, rule))
            })
            .collect();
        for (ix, (id, rule)) in rules.iter().enumerate() {
            let Some(pid) = rule.pid else { continue };
            for (other_id, other) in rules[..ix].iter().filter(|(other, _)| other != id) {
                let is_same_interface = (other.vid, other.pid) == (rule.vid, Some(pid))
                    && (other.usage_page, other.usage_id, other.interface_number)
                        == (rule.usage_page, rule.usage_id, rule.interface_number);
                assert!(
                    !is_same_interface,
                    "{id} and {other_id} both claim {:04X}:{pid:04X}",
                    rule.vid
                );
            }
        }
    }

    #[test]
    fn registry_registers_all_vendor_drivers() {
        let registry = build_registry();
        assert_eq!(registry.drivers().len(), 17);
        assert!(
            registry
                .drivers()
                .iter()
                .any(|d| d.driver_id == "mchose-hid")
        );
    }
}
