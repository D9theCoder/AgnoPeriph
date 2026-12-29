//! Mice and receivers that speak the XVI page/command protocol.

use agnoperiph_core::{ButtonId, ConnectionKind, LiftOffDistance, VendorKind};

use ConnectionKind::{WiredUsb, WirelessDongle24Ghz};
use LiftOffDistance::{High, Low, Medium};
use VendorKind::{
    AttackShark, Crdrako, GWolves, Glorious, Hitscan, Lamzu, LunaFury, Pwnage, Rawm, Unius, Vancer,
};

type LodCodes = &'static [(LiftOffDistance, u8)];

/// `0x87` is 0.7 mm: the top bit marks tenths of a millimetre.
const LOD_AURORA: LodCodes = &[(Low, 0x87), (Medium, 1), (High, 2)];
const LOD_MEDIUM_HIGH: LodCodes = &[(Medium, 1), (High, 2)];
const LOD_INDEX: LodCodes = &[(Low, 0), (Medium, 1), (High, 2)];
const LOD_LOW_HIGH: LodCodes = &[(Low, 1), (High, 2)];
const LOD_GWOLVES_SHORT: LodCodes = &[(Low, 7), (Medium, 1), (High, 2)];

/// Which command set the firmware implements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Dialect {
    /// Every setting has a page/command read and write.
    Paged,
    /// DPI uses pages; the other settings use the short G-Wolves frame.
    GWolves,
    /// Glorious core2: settings are write-only, so only battery and firmware can be shown.
    BatteryOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct XviProduct {
    pub vid: u16,
    pub pid: u16,
    pub vendor: VendorKind,
    pub name: &'static str,
    pub connection: ConnectionKind,
    pub polling_hz: (u16, u16),
    pub dpi_max: u32,
    pub max_stages: u8,
    pub max_debounce_ms: u8,
    pub lods: LodCodes,
    pub dialect: Dialect,
    /// Address byte of the mouse; wired LunaFury and CRDRAKO mice answer on 0.
    pub target: u8,
}

/// One row: ids, vendor, name, connection, slowest and fastest rate, sensor, stages, debounce,
/// lift-off codes, dialect and target.
macro_rules! products {
    ($(($vid:literal, $pid:literal, $vendor:ident, $name:literal, $connection:ident,
        $min_hz:literal, $max_hz:literal, $dpi:literal, $stages:literal, $debounce:literal,
        $lods:ident, $dialect:ident, $target:literal);)*) => {
        pub const PRODUCTS: &[XviProduct] = &[$(XviProduct {
            vid: $vid,
            pid: $pid,
            vendor: $vendor,
            name: $name,
            connection: $connection,
            polling_hz: ($min_hz, $max_hz),
            dpi_max: $dpi,
            max_stages: $stages,
            max_debounce_ms: $debounce,
            lods: $lods,
            dialect: Dialect::$dialect,
            target: $target,
        }),*];
    };
}

products! {
    (0x373E, 0x0098, Rawm, "RAWM Leviathan V4 GT", WiredUsb, 125, 8000, 45_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x0099, Rawm, "RAWM Leviathan V4 GT", WirelessDongle24Ghz, 125, 8000, 45_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x0016, Lamzu, "Lamzu Maya X V2", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x001C, Lamzu, "Lamzu Maya X", WiredUsb, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x001D, Lamzu, "Lamzu Maya X", WirelessDongle24Ghz, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x001E, Lamzu, "Lamzu Maya X", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x006A, Crdrako, "CRDRAKO KO-ONE", WiredUsb, 125, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 0);
    (0x373E, 0x006B, Crdrako, "CRDRAKO KO-ONE", WirelessDongle24Ghz, 125, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x0032, LunaFury, "LunaFury LUNA33", WiredUsb, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 0);
    (0x373E, 0x0033, LunaFury, "LunaFury LUNA33", WirelessDongle24Ghz, 125, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x0054, LunaFury, "LunaFury TYPE33", WiredUsb, 125, 8000, 30_000, 5, 15, LOD_AURORA, Paged, 0);
    (0x373E, 0x0084, LunaFury, "LunaFury TYPE33", WirelessDongle24Ghz, 125, 8000, 30_000, 5, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x0046, AttackShark, "Attack Shark R5 Ultra", WiredUsb, 125, 1000, 42_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x0047, AttackShark, "Attack Shark R5 Ultra", WirelessDongle24Ghz, 125, 8000, 42_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x0021, AttackShark, "Attack Shark R6", WiredUsb, 125, 1000, 42_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x0022, AttackShark, "Attack Shark R6", WirelessDongle24Ghz, 125, 8000, 42_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x003A, AttackShark, "Attack Shark R8", WiredUsb, 125, 1000, 42_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x003B, AttackShark, "Attack Shark R8", WirelessDongle24Ghz, 125, 8000, 42_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x0066, Vancer, "Vancer Akitsu Medium 3950", WiredUsb, 500, 1000, 30_000, 5, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x0067, Vancer, "Vancer Akitsu Medium 3950", WirelessDongle24Ghz, 500, 8000, 30_000, 5, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x003C, Unius, "Unius Black Lotus", WiredUsb, 500, 1000, 26_000, 5, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x003D, Unius, "Unius Black Lotus", WirelessDongle24Ghz, 500, 8000, 26_000, 5, 15, LOD_AURORA, Paged, 2);
    (0x373E, 0x0009, Vancer, "Vancer Akitsu 3395", WiredUsb, 500, 1000, 26_000, 5, 15, LOD_MEDIUM_HIGH, Paged, 2);
    (0x373E, 0x000A, Vancer, "Vancer Akitsu 3395", WirelessDongle24Ghz, 500, 8000, 26_000, 5, 15, LOD_MEDIUM_HIGH, Paged, 2);
    (0x37B0, 0x0001, Lamzu, "Lamzu Aurora 8K Receiver", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0003, Lamzu, "Lamzu Aurora 1K Receiver", WirelessDongle24Ghz, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0005, Lamzu, "Lamzu Tachi", WiredUsb, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x000B, Lamzu, "Lamzu Tachi", WirelessDongle24Ghz, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x000C, Lamzu, "Lamzu Tachi", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0007, Lamzu, "Lamzu Paro Aurora", WiredUsb, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x000D, Lamzu, "Lamzu Paro Aurora", WirelessDongle24Ghz, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x000E, Lamzu, "Lamzu Paro Aurora", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0009, Lamzu, "Lamzu Inca 8K", WiredUsb, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x000F, Lamzu, "Lamzu Inca 8K", WirelessDongle24Ghz, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0010, Lamzu, "Lamzu Inca 8K", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0011, Lamzu, "Lamzu Maya", WiredUsb, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0013, Lamzu, "Lamzu Maya", WirelessDongle24Ghz, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0015, Lamzu, "Lamzu Maya", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0017, Lamzu, "Lamzu Thorn", WiredUsb, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0019, Lamzu, "Lamzu Thorn", WirelessDongle24Ghz, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x001B, Lamzu, "Lamzu Thorn", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x001C, Lamzu, "Lamzu Tachi Lite", WiredUsb, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x001E, Lamzu, "Lamzu Tachi Lite", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x001F, Lamzu, "Lamzu Maya X V2", WiredUsb, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0021, Lamzu, "Lamzu Thorn V2", WiredUsb, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0023, Lamzu, "Lamzu Thorn V2", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0025, Lamzu, "Lamzu Atlantis OG Champion", WiredUsb, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0027, Lamzu, "Lamzu Atlantis OG Champion", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0028, Lamzu, "Lamzu Atlantis Mini", WiredUsb, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x002A, Lamzu, "Lamzu Atlantis Mini", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x002B, Lamzu, "Lamzu Atlantis Mini", WirelessDongle24Ghz, 125, 1000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x002C, Lamzu, "Lamzu Maya M (54H20)", WiredUsb, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x002E, Lamzu, "Lamzu Maya M / Thorn V2 8K Receiver", WirelessDongle24Ghz, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0030, Lamzu, "Lamzu Thorn V2 (54H20)", WiredUsb, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0032, Lamzu, "Lamzu Thorn V2 (54H20)", WirelessDongle24Ghz, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0034, Lamzu, "Lamzu DM198 (54H20)", WiredUsb, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0036, Lamzu, "Lamzu Aurora 54H20 8K Receiver", WirelessDongle24Ghz, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0038, Lamzu, "Lamzu DM198_OP (54H20)", WiredUsb, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x003A, Lamzu, "Lamzu Maya X (54H20)", WiredUsb, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x003B, Lamzu, "Lamzu Maya X (54H20)", WirelessDongle24Ghz, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x003C, Lamzu, "Lamzu Maya (54H20)", WiredUsb, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x003E, Lamzu, "Lamzu Atlantis Mini (54H20)", WiredUsb, 500, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x003F, Lamzu, "Lamzu Atlantis Mini (54H20)", WirelessDongle24Ghz, 125, 8000, 30_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0040, Lamzu, "Lamzu Thorn V2 (54H20 3955)", WiredUsb, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0042, Lamzu, "Lamzu Orcus", WiredUsb, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0044, Lamzu, "Lamzu Maya X (LM20)", WiredUsb, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0046, Lamzu, "Lamzu Mini (LM20)", WiredUsb, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0048, Lamzu, "Lamzu Aurora LM20 8K Receiver", WirelessDongle24Ghz, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0050, Lamzu, "Lamzu Maya (LM20)", WiredUsb, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0052, Lamzu, "Lamzu Maya M (LM20)", WiredUsb, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0054, Lamzu, "Lamzu Mini (LM20)", WirelessDongle24Ghz, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0056, Lamzu, "Lamzu Orcus V2 (LM20)", WiredUsb, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x0058, Lamzu, "Lamzu LX11 (LM20)", WiredUsb, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x37B0, 0x005A, Lamzu, "Lamzu Inca V2 (LM20)", WiredUsb, 500, 8000, 50_000, 6, 15, LOD_AURORA, Paged, 2);
    (0x3662, 0x2001, Pwnage, "Pwnage StormBreaker V2", WiredUsb, 125, 8000, 30_000, 6, 30, LOD_INDEX, Paged, 2);
    (0x3662, 0x2002, Pwnage, "Pwnage StormBreaker V2", WirelessDongle24Ghz, 125, 8000, 30_000, 6, 30, LOD_INDEX, Paged, 2);
    (0x3662, 0x2003, Pwnage, "Pwnage StormBreaker Max CF", WiredUsb, 125, 8000, 30_000, 6, 30, LOD_INDEX, Paged, 2);
    (0x3662, 0x2004, Pwnage, "Pwnage StormBreaker Max CF", WirelessDongle24Ghz, 125, 8000, 30_000, 6, 30, LOD_INDEX, Paged, 2);
    (0x3662, 0x2005, Pwnage, "Pwnage Trinity CF", WiredUsb, 125, 8000, 30_000, 6, 30, LOD_INDEX, Paged, 2);
    (0x3662, 0x2006, Pwnage, "Pwnage Trinity CF", WirelessDongle24Ghz, 125, 8000, 30_000, 6, 30, LOD_INDEX, Paged, 2);
    (0x3770, 0x0136, Hitscan, "Hitscan Hyperlight X", WiredUsb, 125, 1000, 30_000, 4, 15, LOD_AURORA, Paged, 2);
    (0x3770, 0x0194, Hitscan, "Hitscan Hyperlight N", WiredUsb, 125, 1000, 30_000, 4, 15, LOD_AURORA, Paged, 2);
    (0x3770, 0x0300, Hitscan, "Hitscan Hyperlight", WirelessDongle24Ghz, 125, 8000, 30_000, 4, 15, LOD_AURORA, Paged, 2);
    (0x33E4, 0x3908, GWolves, "G-Wolves VUK", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_GWOLVES_SHORT, GWolves, 2);
    (0x33E4, 0x3917, GWolves, "G-Wolves VUK", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_GWOLVES_SHORT, GWolves, 2);
    (0x33E4, 0x7904, GWolves, "G-Wolves HT-S2", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x7913, GWolves, "G-Wolves HT-S2", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x3708, GWolves, "G-Wolves Fenir Max", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_GWOLVES_SHORT, GWolves, 2);
    (0x33E4, 0x3717, GWolves, "G-Wolves Fenir Max", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_GWOLVES_SHORT, GWolves, 2);
    (0x33E4, 0x5308, GWolves, "G-Wolves HTS Ultra", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_GWOLVES_SHORT, GWolves, 2);
    (0x33E4, 0x5317, GWolves, "G-Wolves HTS Ultra", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_GWOLVES_SHORT, GWolves, 2);
    (0x33E4, 0x7704, GWolves, "G-Wolves HTR", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x7713, GWolves, "G-Wolves HTR", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x3508, GWolves, "G-Wolves Fenrir", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_GWOLVES_SHORT, GWolves, 2);
    (0x33E4, 0x3517, GWolves, "G-Wolves Fenrir", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_GWOLVES_SHORT, GWolves, 2);
    (0x33E4, 0x7908, GWolves, "G-Wolves HT-S2 Pro", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_GWOLVES_SHORT, GWolves, 2);
    (0x33E4, 0x7917, GWolves, "G-Wolves HT-S2 Pro", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_GWOLVES_SHORT, GWolves, 2);
    (0x33E4, 0x5808, GWolves, "G-Wolves HSK Pro", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5817, GWolves, "G-Wolves HSK Pro", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x2708, GWolves, "G-Wolves HTX Mini", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x2717, GWolves, "G-Wolves HTX Mini", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x7204, GWolves, "G-Wolves HSK Lite", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x7203, GWolves, "G-Wolves HSK Lite", WirelessDongle24Ghz, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5807, GWolves, "G-Wolves HSK Pro", WirelessDongle24Ghz, 125, 4000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5407, GWolves, "G-Wolves HTS Plus", WirelessDongle24Ghz, 125, 4000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5707, GWolves, "G-Wolves HTX", WirelessDongle24Ghz, 125, 4000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5907, GWolves, "G-Wolves HSK Plus", WirelessDongle24Ghz, 125, 4000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5408, GWolves, "G-Wolves HTS Plus", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5417, GWolves, "G-Wolves HTS Plus", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5708, GWolves, "G-Wolves HTX", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5717, GWolves, "G-Wolves HTX", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5908, GWolves, "G-Wolves HSK Plus", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5917, GWolves, "G-Wolves HSK Plus", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x7708, GWolves, "G-Wolves HTR Pro", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x7717, GWolves, "G-Wolves HTR Pro", WirelessDongle24Ghz, 125, 8000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5804, GWolves, "G-Wolves HSK Pro ACE", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5803, GWolves, "G-Wolves HSK Pro ACE", WirelessDongle24Ghz, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5404, GWolves, "G-Wolves HTS Plus ACE", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5403, GWolves, "G-Wolves HTS Plus ACE", WirelessDongle24Ghz, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5704, GWolves, "G-Wolves HTX ACE", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5703, GWolves, "G-Wolves HTX ACE", WirelessDongle24Ghz, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5904, GWolves, "G-Wolves HSK Plus ACE", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x5903, GWolves, "G-Wolves HSK Plus ACE", WirelessDongle24Ghz, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x001A, GWolves, "G-Wolves HT-S ACE", WiredUsb, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x33E4, 0x00AA, GWolves, "G-Wolves HT-S ACE", WirelessDongle24Ghz, 125, 1000, 26_000, 7, 30, LOD_LOW_HIGH, GWolves, 2);
    (0x258A, 0x201B, Glorious, "Glorious Model O2 Pro", WiredUsb, 125, 1000, 26_000, 6, 16, LOD_LOW_HIGH, BatteryOnly, 2);
    (0x258A, 0x2035, Glorious, "Glorious Model O2 Pro", WirelessDongle24Ghz, 125, 1000, 26_000, 6, 16, LOD_LOW_HIGH, BatteryOnly, 2);
    (0x258A, 0x201C, Glorious, "Glorious Model D2 Pro", WiredUsb, 125, 1000, 26_000, 6, 16, LOD_LOW_HIGH, BatteryOnly, 2);
    (0x258A, 0x2036, Glorious, "Glorious Model D2 Pro", WirelessDongle24Ghz, 125, 1000, 26_000, 6, 16, LOD_LOW_HIGH, BatteryOnly, 2);
}

impl XviProduct {
    /// Sleep timers that the brand's own software offers, in seconds (`0` = never).
    pub fn sleep_options_s(&self) -> &'static [u16] {
        match (self.dialect, self.vendor) {
            (Dialect::Paged, LunaFury) => &[0, 60, 120, 180, 300, 600, 900, 1800],
            (Dialect::Paged, Vancer) => &[60, 120, 180, 300, 600, 900, 1800],
            (Dialect::Paged, Hitscan) => &[0, 10, 30, 60, 300, 600],
            (Dialect::Paged, Pwnage) => &[30, 60, 120, 180, 300, 600],
            (Dialect::Paged, _) => &[10, 30, 60, 300, 600, 1800],
            _ => &[],
        }
    }

    pub fn has_angle_tuning(&self) -> bool {
        self.dialect == Dialect::Paged && matches!(self.vendor, LunaFury | Hitscan)
    }

    /// Buttons with a documented remap record. Both brands protect the left button.
    pub fn buttons(&self) -> &'static [ButtonId] {
        match self.vendor {
            LunaFury => &[
                ButtonId::Right,
                ButtonId::Middle,
                ButtonId::Back,
                ButtonId::Forward,
            ],
            Hitscan => &[
                ButtonId::Right,
                ButtonId::Middle,
                ButtonId::Back,
                ButtonId::Forward,
                ButtonId::Dpi,
            ],
            _ => &[],
        }
    }
}

pub fn lookup_product(vid: u16, pid: u16) -> Option<XviProduct> {
    PRODUCTS
        .iter()
        .copied()
        .find(|product| product.vid == vid && product.pid == pid)
}
