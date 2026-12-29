//! Which mice and receivers speak CompX Report-8, and what each one can do.
//!
//! USB product ids do not identify a CompX mouse: one receiver id serves several brands. The
//! handshake returns a company id (CID) and a model id (MID), and those select the model here.

use agnoperiph_core::{ButtonId, ConnectionKind, LiftOffDistance, VendorKind};

use crate::buttons::{EIGHT_BUTTONS, SIX_BUTTONS};
use crate::protocol::{DpiEncoding, SLEEP_UNITS_LAMZU, SLEEP_UNITS_PULSAR, flash};

use ConnectionKind::{WiredUsb, WirelessDongle24Ghz};
use DpiEncoding::{Flat50, Flat50Doubled, Om76, Sensor3955};
use LiftOffDistance::{High, Low, Medium, TenthsMm};

pub const COMPX_VID: u16 = 0x3554;
pub const ARESON_VID: u16 = 0x25A7;
pub const GWOLVES_VID: u16 = 0x33E4;
pub const CHERRY_VID: u16 = 0x046A;

type LodCodes = &'static [(LiftOffDistance, u8)];

const LOD_THREE: LodCodes = &[(Low, 3), (Medium, 1), (High, 2)];
const LOD_MEDIUM_HIGH: LodCodes = &[(Medium, 1), (High, 2)];
const LOD_LOW_MEDIUM: LodCodes = &[(Low, 1), (Medium, 2)];
const LOD_LOW_HIGH: LodCodes = &[(Low, 1), (High, 2)];
const LOD_V8S: LodCodes = &[
    (TenthsMm(7), 1),
    (TenthsMm(9), 2),
    (TenthsMm(12), 3),
    (TenthsMm(14), 4),
    (TenthsMm(16), 5),
];

/// Where a brand's own software writes the sleep timer. The first address is the one it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SleepTimer {
    pub addresses: &'static [u16],
    /// Values its software offers, in steps of ten seconds.
    pub units: &'static [u8],
}

const SLEEP_MIRRORED: &[u16] = &[flash::SLEEP, flash::PERFORMANCE_TIME];
/// G-Wolves only documents the first five slots.
const FIVE_BUTTONS: &[ButtonId] = SIX_BUTTONS.split_at(5).0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct CompxModel {
    pub vendor: VendorKind,
    pub name: &'static str,
    pub encoding: DpiEncoding,
    pub dpi_min: u32,
    pub dpi_max: u32,
    pub dpi_step: u32,
    pub max_stages: u8,
    pub max_debounce_ms: u8,
    /// Lift-off heights and their flash codes. Empty when the codes are not documented.
    pub lods: LodCodes,
    /// `None` when the brand's sleep byte is not documented.
    pub sleep: Option<SleepTimer>,
    pub has_angle_tuning: bool,
    /// Buttons whose table slot is documented. Empty when the brand's table is not.
    pub buttons: &'static [ButtonId],
    /// Whether a button can tilt the wheel.
    pub has_tilt_actions: bool,
}

impl CompxModel {
    const fn with_sleep(mut self, addresses: &'static [u16], units: &'static [u8]) -> Self {
        self.sleep = Some(SleepTimer { addresses, units });
        self
    }

    const fn with_angle_tuning(mut self) -> Self {
        self.has_angle_tuning = true;
        self
    }

    const fn with_buttons(mut self, buttons: &'static [ButtonId]) -> Self {
        self.buttons = buttons;
        self
    }

    const fn with_tilt_actions(mut self) -> Self {
        self.has_tilt_actions = true;
        self
    }
}

const fn model(
    vendor: VendorKind,
    name: &'static str,
    encoding: DpiEncoding,
    dpi_max: u32,
    max_stages: u8,
    max_debounce_ms: u8,
    lods: LodCodes,
) -> CompxModel {
    CompxModel {
        vendor,
        name,
        encoding,
        dpi_min: 50,
        dpi_max,
        dpi_step: 50,
        max_stages,
        max_debounce_ms,
        lods,
        sleep: None,
        has_angle_tuning: false,
        buttons: &[],
        has_tilt_actions: false,
    }
}

const REDRAGON_M933_ULT: CompxModel = CompxModel {
    dpi_step: 10,
    ..model(
        VendorKind::Redragon,
        "Redragon M933-ULT",
        Om76,
        45_000,
        5,
        15,
        LOD_LOW_MEDIUM,
    )
    .with_sleep(&[flash::SLEEP], SLEEP_UNITS_LAMZU)
    .with_buttons(SIX_BUTTONS)
};
const TERRA_PRO: CompxModel = model(
    VendorKind::Teevolution,
    "Teevolution Terra Pro",
    Flat50Doubled,
    42_000,
    4,
    20,
    LOD_THREE,
)
.with_sleep(&[flash::SLEEP], SLEEP_UNITS_PULSAR)
.with_buttons(SIX_BUTTONS)
.with_tilt_actions();
const HELIOS: CompxModel = model(
    VendorKind::Fantech,
    "Fantech Helios II Pro",
    Flat50,
    26_000,
    8,
    15,
    LOD_THREE,
)
.with_sleep(SLEEP_MIRRORED, SLEEP_UNITS_PULSAR)
.with_buttons(SIX_BUTTONS);
const XTRFY_M64: CompxModel = model(
    VendorKind::CherryXtrfy,
    "Cherry Xtrfy M64 Pro",
    Flat50,
    26_000,
    8,
    15,
    LOD_LOW_HIGH,
);

const fn scyrox_v8(name: &'static str) -> CompxModel {
    model(VendorKind::Scyrox, name, Flat50, 30_000, 5, 30, LOD_THREE)
        .with_sleep(SLEEP_MIRRORED, SLEEP_UNITS_LAMZU)
        .with_angle_tuning()
        .with_buttons(SIX_BUTTONS)
}

const fn zaopin(name: &'static str, dpi_max: u32, lods: LodCodes) -> CompxModel {
    model(VendorKind::Zaopin, name, Flat50, dpi_max, 8, 15, lods).with_buttons(SIX_BUTTONS)
}

const SLEEP_UNITS_GRAVASTAR: &[u8] = &[1, 3, 6, 12, 18, 30, 60, 90];

const fn gravastar(name: &'static str, dpi_max: u32, lods: LodCodes) -> CompxModel {
    model(
        VendorKind::GravaStar,
        name,
        Flat50Doubled,
        dpi_max,
        8,
        15,
        lods,
    )
    .with_sleep(&[flash::SLEEP], SLEEP_UNITS_GRAVASTAR)
    .with_buttons(SIX_BUTTONS)
}

const fn gwolves(name: &'static str) -> CompxModel {
    model(VendorKind::GWolves, name, Flat50, 26_000, 8, 15, LOD_THREE).with_buttons(FIVE_BUTTONS)
}

const fn pulsar(name: &'static str, dpi_max: u32) -> CompxModel {
    model(VendorKind::Pulsar, name, Flat50, dpi_max, 8, 15, LOD_THREE).with_buttons(SIX_BUTTONS)
}

/// Resolves the identity that the handshake returned on `vid`.
pub fn model_for_identity(vid: u16, cid: u8, mid: u8) -> Option<CompxModel> {
    if vid == GWOLVES_VID {
        // G-Wolves firmware reports 0 for the first HTS Plus; the vendor tool reads it as 2.
        return Some(gwolves(match mid {
            0 | 2 | 8 => "G-Wolves HTS Plus",
            4 | 6 => "G-Wolves Lycan",
            5 | 7 => "G-Wolves HTX Ultra",
            9 => "G-Wolves Fenrir Pro",
            10 => "G-Wolves HTX Mini",
            11 => "G-Wolves HTS Plus Pro",
            12 => "G-Wolves WARG",
            13 => "G-Wolves HTX Mini Asym",
            17 => "G-Wolves Fenrir Asym",
            _ => return None,
        }));
    }
    if vid == ARESON_VID {
        return (cid == 6).then(|| pulsar("Pulsar X2 Wireless", 20_000));
    }
    if vid != COMPX_VID {
        return None;
    }
    Some(match (cid, mid) {
        (0x06, 1..=0x15) => {
            let model = pulsar("Pulsar Wireless Mouse", 26_000)
                .with_sleep(&[flash::PERFORMANCE_TIME], SLEEP_UNITS_PULSAR);
            // The X2A and X2 Custom models have two more buttons on the right side.
            if matches!(mid, 0x08 | 0x09 | 0x12 | 0x13) {
                model.with_buttons(EIGHT_BUTTONS)
            } else {
                model
            }
        }
        (0x07, 1) => zaopin("Zaopin Z1 Pro", 26_000, LOD_MEDIUM_HIGH),
        (0x07, 2 | 11) => zaopin("Zaopin Z2", 26_000, LOD_MEDIUM_HIGH),
        (0x07, 3) => zaopin("Zaopin Z2 mini", 26_000, LOD_MEDIUM_HIGH),
        (0x07, 4) => zaopin("Zaopin Z1 Pro Max", 30_000, LOD_THREE),
        (0x07, 5) => zaopin("Zaopin Z2 Max", 30_000, LOD_THREE),
        (0x07, 6) => zaopin("Zaopin Z2 mini Max", 30_000, LOD_THREE),
        (0x0E, _) => TERRA_PRO,
        (0x12, 1 | 2) => gravastar("GravaStar Mercury", 26_000, LOD_MEDIUM_HIGH),
        (0x12, 3..=5) => gravastar("GravaStar Mercury Pro", 32_000, LOD_THREE),
        (0x17, 0x2F) => REDRAGON_M933_ULT,
        (0x3E, 1 | 10 | 11) => scyrox_v8("Scyrox V8"),
        (0x3E, 2 | 12 | 13) => scyrox_v8("Scyrox V6"),
        (0x3E, 5) => model(
            VendorKind::Scyrox,
            "Scyrox V8S",
            Sensor3955,
            50_000,
            5,
            30,
            LOD_V8S,
        )
        .with_sleep(SLEEP_MIRRORED, SLEEP_UNITS_LAMZU)
        .with_angle_tuning()
        .with_buttons(SIX_BUTTONS),
        (0x7C, 0x0E) => attack_shark("Attack Shark RS3 Ultra", 52_000),
        (0x7C, 0x13) => attack_shark("Attack Shark V2 Air", 60_000),
        _ => return None,
    })
}

const fn attack_shark(name: &'static str, dpi_max: u32) -> CompxModel {
    model(
        VendorKind::AttackShark,
        name,
        Sensor3955,
        dpi_max,
        5,
        15,
        &[],
    )
    .with_sleep(SLEEP_MIRRORED, SLEEP_UNITS_LAMZU)
    .with_angle_tuning()
    .with_buttons(SIX_BUTTONS)
}

/// How an interface tells which mouse it carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Identity {
    /// Only the handshake decides. An unknown or missing identity is refused.
    Handshake,
    /// The product id is exclusive to this model.
    Fixed(CompxModel),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct CompxInterface {
    pub vid: u16,
    pub pid: u16,
    pub connection: ConnectionKind,
    pub label: &'static str,
    pub max_hz: u16,
    pub identity: Identity,
    /// The mouse must be put under host control (`0x03`) around flash access.
    pub needs_host_control: bool,
}

const fn interface(
    vid: u16,
    pid: u16,
    connection: ConnectionKind,
    label: &'static str,
    max_hz: u16,
) -> CompxInterface {
    CompxInterface {
        vid,
        pid,
        connection,
        label,
        max_hz,
        identity: Identity::Handshake,
        needs_host_control: false,
    }
}

impl CompxInterface {
    const fn with_host_control(mut self) -> Self {
        self.needs_host_control = true;
        self
    }

    const fn fixed(mut self, model: CompxModel) -> Self {
        self.identity = Identity::Fixed(model);
        self
    }
}

const SCYROX: &str = "Scyrox / Attack Shark Mouse";

pub const INTERFACES: &[CompxInterface] = &[
    interface(COMPX_VID, 0xF515, WiredUsb, SCYROX, 8000),
    interface(COMPX_VID, 0xF517, WirelessDongle24Ghz, SCYROX, 8000),
    interface(COMPX_VID, 0xF5F6, WiredUsb, "Scyrox V8", 1000),
    interface(COMPX_VID, 0xF5F7, WirelessDongle24Ghz, "Scyrox V8", 8000),
    interface(COMPX_VID, 0xF526, WiredUsb, "Zaopin Mouse", 1000),
    interface(COMPX_VID, 0xF524, WirelessDongle24Ghz, "Zaopin Mouse", 8000),
    interface(COMPX_VID, 0xF527, WirelessDongle24Ghz, "Zaopin Mouse", 8000),
    interface(
        COMPX_VID,
        0xFB35,
        WirelessDongle24Ghz,
        "Redragon M933-ULT",
        8000,
    ),
    interface(COMPX_VID, 0xFB36, WiredUsb, "Redragon M933-ULT", 1000).fixed(REDRAGON_M933_ULT),
    interface(
        COMPX_VID,
        0xF54B,
        WirelessDongle24Ghz,
        "GravaStar Mouse",
        8000,
    )
    .with_host_control(),
    interface(
        COMPX_VID,
        0xF575,
        WirelessDongle24Ghz,
        "GravaStar Mouse",
        8000,
    )
    .with_host_control(),
    interface(
        COMPX_VID,
        0xF548,
        WirelessDongle24Ghz,
        "GravaStar Mouse",
        8000,
    )
    .with_host_control(),
    interface(
        COMPX_VID,
        0xF577,
        WirelessDongle24Ghz,
        "GravaStar Mouse",
        8000,
    )
    .with_host_control(),
    interface(COMPX_VID, 0xF576, WiredUsb, "GravaStar Mouse", 1000).with_host_control(),
    interface(COMPX_VID, 0xF549, WiredUsb, "GravaStar Mouse", 1000).with_host_control(),
    interface(
        COMPX_VID,
        0xF520,
        WirelessDongle24Ghz,
        "Teevolution Mouse",
        8000,
    )
    .with_host_control(),
    interface(
        COMPX_VID,
        0xF523,
        WirelessDongle24Ghz,
        "Teevolution Mouse",
        8000,
    )
    .with_host_control(),
    interface(
        COMPX_VID,
        0xF5BB,
        WirelessDongle24Ghz,
        "Teevolution Mouse",
        8000,
    )
    .with_host_control(),
    interface(COMPX_VID, 0xF522, WiredUsb, "Teevolution Mouse", 8000).with_host_control(),
    interface(
        COMPX_VID,
        0xF521,
        WirelessDongle24Ghz,
        "Fantech Helios II Pro",
        4000,
    )
    .with_host_control()
    .fixed(HELIOS),
    interface(COMPX_VID, 0xF507, WiredUsb, "Pulsar Wireless Mouse", 1000).with_host_control(),
    interface(
        COMPX_VID,
        0xF508,
        WirelessDongle24Ghz,
        "Pulsar Wireless Mouse",
        4000,
    )
    .with_host_control(),
    interface(
        COMPX_VID,
        0xF509,
        WirelessDongle24Ghz,
        "Pulsar Wireless Mouse",
        4000,
    )
    .with_host_control(),
    interface(ARESON_VID, 0xFA7B, WiredUsb, "Pulsar X2 Wireless", 1000).with_host_control(),
    interface(
        ARESON_VID,
        0xFA7C,
        WirelessDongle24Ghz,
        "Pulsar X2 Wireless",
        1000,
    )
    .with_host_control(),
    interface(CHERRY_VID, 0x0332, WiredUsb, "Cherry Xtrfy M64 Pro", 1000)
        .with_host_control()
        .fixed(XTRFY_M64),
    interface(
        CHERRY_VID,
        0x0330,
        WirelessDongle24Ghz,
        "Cherry Xtrfy M64 Pro",
        1000,
    )
    .with_host_control()
    .fixed(XTRFY_M64),
    interface(
        GWOLVES_VID,
        0x3854,
        WirelessDongle24Ghz,
        "G-Wolves Mouse",
        8000,
    ),
    interface(GWOLVES_VID, 0x5618, WiredUsb, "G-Wolves HTX Ultra", 1000)
        .fixed(gwolves("G-Wolves HTX Ultra")),
    interface(GWOLVES_VID, 0x5619, WiredUsb, "G-Wolves HTX Ultra", 1000)
        .fixed(gwolves("G-Wolves HTX Ultra")),
    interface(GWOLVES_VID, 0x5219, WiredUsb, "G-Wolves HTS Plus Pro", 1000)
        .fixed(gwolves("G-Wolves HTS Plus Pro")),
    interface(GWOLVES_VID, 0x5418, WiredUsb, "G-Wolves HTS Plus", 1000)
        .fixed(gwolves("G-Wolves HTS Plus")),
    interface(GWOLVES_VID, 0x5419, WiredUsb, "G-Wolves HTS Plus", 1000)
        .fixed(gwolves("G-Wolves HTS Plus")),
    interface(GWOLVES_VID, 0x4718, WiredUsb, "G-Wolves Lycan", 1000)
        .fixed(gwolves("G-Wolves Lycan")),
    interface(GWOLVES_VID, 0x4719, WiredUsb, "G-Wolves Lycan", 1000)
        .fixed(gwolves("G-Wolves Lycan")),
    interface(GWOLVES_VID, 0x3619, WiredUsb, "G-Wolves Fenrir Pro", 1000)
        .fixed(gwolves("G-Wolves Fenrir Pro")),
    interface(GWOLVES_VID, 0x2719, WiredUsb, "G-Wolves HTX Mini", 1000)
        .fixed(gwolves("G-Wolves HTX Mini")),
    interface(GWOLVES_VID, 0x4219, WiredUsb, "G-Wolves WARG", 1000).fixed(gwolves("G-Wolves WARG")),
    interface(
        GWOLVES_VID,
        0x2619,
        WiredUsb,
        "G-Wolves HTX Mini Asym",
        1000,
    )
    .fixed(gwolves("G-Wolves HTX Mini Asym")),
    interface(GWOLVES_VID, 0x3519, WiredUsb, "G-Wolves Fenrir Asym", 1000)
        .fixed(gwolves("G-Wolves Fenrir Asym")),
];

pub fn lookup_interface(vid: u16, pid: u16) -> Option<CompxInterface> {
    INTERFACES
        .iter()
        .copied()
        .find(|entry| entry.vid == vid && entry.pid == pid)
}
