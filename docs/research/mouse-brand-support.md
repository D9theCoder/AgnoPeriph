# Mouse Brand Support Research

**Date:** 2026-12-22
**Method:** read the source of the reference projects and this repository's match rules. No device was opened and no app was run, so every statement about AgnoPeriph's behavior comes from its code.

**Status, 2026-12-22:** steps 1 to 4 of this plan are implemented and tested against simulated devices only. The gaps below describe the code before that work.

## 1. Summary

1. **Fix the brands already listed first.** Three mice that AgnoPeriph cannot configure today (Superlight 2, SUPERSTRIKE, Viper V4 Pro) are used by about one third of tracked CS2 and VALORANT professionals.
2. **Two shared wire formats cover most of the smaller missing brands.** AgnoPeriph already implements both, but inside brand-specific crates.
3. **The large missing brands each need their own driver.** ASUS and HyperX have the best evidence. Corsair and SteelSeries need extra design work.
4. **ZOWIE should wait.** Its known protocol gives battery only.

## 2. Gaps in brands already listed

| Brand | Gap | Evidence in this repository | Reference |
| --- | --- | --- | --- |
| Logitech | No `0x2202` (extended DPI) or `0x8061` (extended report rate). The driver probes only `0x2201` and `0x8060`, and it creates no pointer capabilities without `0x2201`. | `driver-logitech/src/lib.rs:459` | Solaar dumps of the Superlight 2 (`40A9`) and SUPERSTRIKE (`40BD`) list `0x2202` and `0x8061`, not the older pair |
| Logitech | No `0x1B0C` (SUPERSTRIKE click tuning) | not present | Solaar, OpenMouse |
| Razer | 25 of the 119 product IDs in OpenMouse's catalog. The 94 missing IDs are 70 models. The Viper V4 Pro (`00E5`, `00E6`) is also missing; OpenMouse keeps it in a separate table. | `driver-razer/src/protocol.rs` | openrazer and OpenMouse both define the V4 Pro. It uses the same 90-byte frame with transaction ID `0x1F`. |
| Pulsar | The only match rule is VID `3710`, page `FF02`. Nordic wireless models use `3554:F507`-`F509` (21 models). The first X2 Wireless uses `25A7:FA7B`/`FA7C`. | `driver-pulsar/src/lib.rs` | OpenMouse, pulsar-mouse-linux (MIT) |
| Pulsar | X3 (XS-1) codec is called only from a unit test and has no match rule. The README lists X3. | `driver-pulsar/src/lib.rs:546` | same |
| Lamzu | Aurora codec is called only from a unit test. VIDs `373E`/`37B0` have no match rule. The README lists Maya / Aurora. | `driver-lamzu/src/lib.rs:1182` | OpenMouse `src/lamzu` |

Missing Razer models include Viper Ultimate, Basilisk V2, Basilisk V3 X HyperSpeed, Basilisk V3 Pro 35K, Basilisk V4 Pro, Cobra Pro, DeathAdder V2 Pro, DeathAdder V3 HyperSpeed, Naga Pro and Naga V3 Pro.

### Why these gaps matter

ProSettings, 21 December 2026, share of tracked professionals:

| Mouse | CS2 (964 players) | VALORANT (709 players) |
| --- | --- | --- |
| Superlight 2 | 17.74% | 8.32% |
| SUPERSTRIKE | 9.23% | 6.77% |
| Viper V4 Pro | 7.88% | 18.62% |
| **Total** | **34.85%** | **33.71%** |

This measures professional use, not sales. No reliable 2026 sales share by brand was found.

## 3. Shared format A: CompX Report-8

17-byte frame: report ID `0x08`, command, status, 16-bit address, length, 10 data bytes, checksum. All bytes sum to `0x55`. Page `FF02`. The Lamzu Atlantis, Pulsar and ATK/VGN drivers each contain their own copy.

| Brand | USB IDs | Handshake CID | Evidence level |
| --- | --- | --- | --- |
| Attack Shark (RS3 Ultra, V2 Air) | `3554:F515`, `F517` | `0x7C` | Tested on hardware |
| Scyrox (V8, V8S, V6) | `3554:F515`, `F517`, `F5F6`, `F5F7` | `0x3E` | V8 and V8S tested |
| Zaopin (Z1, Z2) | `3554:F524`, `F526`, `F527` | `0x07` | Z1 PRO tested |
| Redragon M933-ULT | `3554:FB35`, `FB36` | `0x17` | Tested on hardware |
| GravaStar | `3554:F548`, `F549`, `F54B`, `F575`-`F577` | `0x12` | Vendor configuration only |
| Teevolution (Terra Pro) | `3554:F520`, `F522`, `F523`, `F5BB` | `0x0E` | Not checked in detail |
| Fantech Helios II Pro | `3554:F521` | not recorded | Not checked in detail |
| G-Wolves (newer models) | `33E4:3854` receiver, `33E4:5618` and others | model ID only | HTX Ultra tested |
| Cherry Xtrfy M64 Wireless | `046A:0330`, `046A:0332` | not recorded | Reads tested; DPI writes not tested |

**Rules for a shared driver**

- Do not match VID `3554` alone. Attack Shark and Scyrox share the same product IDs. Read the `0x01` handshake (CID, MID) and allow writes only for a known identity.
- Keep these values per model: polling codes, DPI layout, lift-off codes. For example, the 3955 sensor keeps its DPI stages at flash 6912, not 12. Polling byte `0x20` means 2,000 Hz on one Lamzu table and 4,000 Hz on the CompX table.
- Keep factory reset (`0x09`) and upgrade mode (`0x0D`) blocked.

## 4. Shared format B: 64-byte page/command ("XVI")

Frame: `[0, 0, target, length, page, command, data...]`, feature report 0, reply status `0xA1`. The WLmouse and MCHOSE A5 Gen1 drivers already use this frame.

| Brand | USB VID | Evidence level |
| --- | --- | --- |
| Lamzu Maya X, CRDRAKO, Attack Shark R5/R6/R8, Vancer | `373E` | Varies by model |
| G-Wolves (older models) | `33E4` | HTX Mini, HSK Pro, Fenrir and HT-S ACE tested |
| Glorious Model O2 Pro / D2 Pro 4K/8K | `258A` | USB capture of the O2 Pro; own register map |
| Hitscan Hyperlight | `3770` | From the vendor web app, not tested |
| Pwnage (StormBreaker, Trinity) | `3662` | From the vendor web app, not tested |

The frame is the same. Command tables differ in part, so each brand needs its own table and tests.

## 5. Large brands that need a new driver

| Brand | Best sources (licence) | Settings can be read back | Main difficulty | Priority |
| --- | --- | --- | --- | --- |
| **ASUS ROG / TUF** | libratbag (MIT, 22 mouse files), G-Helper (GPL-3.0) | Yes | Stage count and DPI step differ by model. The Omni receiver `1ACE` needs a pair-list lookup. | High |
| **HyperX** | ngenuity-linux-cli (MIT), OpenMouse | Yes | Two protocols. Haste 2 S and Haste 2 Wireless are tested. The old Haste is separate. | High |
| **VAXEE** | OpenMouse | Yes | Allow about 100 ms per reply. E1 Wireless tested on Windows. | High |
| **Corsair** | OpenLinkHub (GPL-3.0, about 40 mice), ckb-next (GPL-2.0) | Yes | Two protocols (NXP, Bragi). Packet size differs by model. OpenLinkHub puts the mouse in software mode. | Medium |
| **SteelSeries** | rivalcfg (WTFPL), libratbag (MIT) | No, except battery and firmware | Many command sets. The app has no way to show a "last written" value. | Medium |
| **Glorious (older)** | libratbag, mxw, glorious-ctl (MIT) | Partly | Four more protocols. Model O/D wired can be read; the wireless line cannot report DPI. | Medium |
| **Ninjutso** | OpenMouse, ClickSync (GPL-2.0) | Yes | OpenMouse has not tested it. ClickSync reports a working Sora V3. | Medium |
| **Turtle Beach / ROCCAT** | OpenMouse, burstcontrol (MIT), libratbag | Yes on tested models | A different protocol for almost every model | Low |
| **Alienware AW620M** | aw620m-macos (MIT) | Yes | One model | Low |
| **Sony INZONE Mouse-A** | inzone-mac (MIT) | Yes | One model, but a clear and complete protocol | Low |
| **Cooler Master MM711** | OpenMouse | Yes | One tested model | Low |

### Not recommended now

- **ZOWIE** (13.38% of CS2 professionals). The only protocol project found reads battery on the EC-CW and says DPI is not exposed over the receiver. Command `A5 09` on the same channel unpairs the mouse. Notebookcheck says the EC1-DW has a web driver, but other reviews say ZOWIE has none.
- **MSI.** Only lighting support was found (OpenRGB).

## 6. Recommended order

| Step | Work | Result |
| --- | --- | --- |
| 1 | Logitech `0x2202` + `0x8061`; Razer V4 Pro and missing IDs; Pulsar and Lamzu match rules | Listed brands work as the README says |
| 2 | One shared CompX crate with handshake identity; move Lamzu, Pulsar and ATK/VGN onto it | Up to 9 more brands |
| 3 | One shared XVI crate; move WLmouse onto it | Up to 5 more brands |
| 4 | ASUS, then HyperX, then VAXEE | First large missing brands |
| 5 | Corsair, SteelSeries | Needs software-mode and write-only design first |

Each step still needs a specification in `docs/protocols/`, mock tests, and a read-only check on a real device before any write.

## 7. Changes needed outside the drivers

- **`CLAUDE.md` section 5** lists the approved references. It does not include OpenRGB, G-Helper, OpenLinkHub, rivalcfg, ngenuity-linux-cli, openrazer or the single-model projects. Approve them before step 4.
- **`VendorKind`** needs new brands. Shared VIDs must get their brand from the handshake, not from the VID.
- **`agnoperiph-core`** needs a "last written, not confirmed" state for write-only mice.
- **Driver registration** is repeated in the CLI and the UI, and a CLI test expects exactly 11 drivers.

## 8. Limits of this research

- "Tested" means tested by the reference project, not by AgnoPeriph.
- OpenMouse is AGPL-3.0 and AgnoPeriph is MIT OR Apache-2.0. Where an MIT source exists, the tables name it.
- Section 2 comes from code reading. A read-only `probe` with a Superlight 2, a Viper V4 Pro or a wireless Pulsar X2 would confirm it.

## 9. Sources

- OpenMouse: <https://github.com/OpenMouse-Project/mouse-protocol> (commit `f9aa90b`)
- libratbag: <https://github.com/libratbag/libratbag> (commit `f77322f`)
- Solaar feature dumps: <https://github.com/pwr-Solaar/Solaar/tree/master/docs/devices>
- openrazer: <https://github.com/openrazer/openrazer> (commit `d2ef627`)
- rivalcfg: <https://github.com/flozz/rivalcfg> (commit `189ff05`)
- G-Helper: <https://github.com/seerge/g-helper>
- OpenLinkHub: <https://github.com/jurkovic-nikola/OpenLinkHub/blob/main/docs/supported-devices.md>
- ckb-next: <https://github.com/ckb-next/ckb-next>
- ngenuity-linux-cli: <https://github.com/PMarinov1994/ngenuity-linux-cli>
- pulsar-mouse-linux: <https://github.com/packerlschupfer/pulsar-mouse-linux>
- compx-mouse-tool (Cherry Xtrfy M64): <https://github.com/commitblyat/compx-mouse-tool>
- mxw: <https://github.com/korkje/mxw>, glorious-ctl: <https://github.com/louis4craft/glorious-ctl>
- ClickSync: <https://github.com/Nuitfanee/ClickSync>
- burstcontrol: <https://github.com/artyomkulimov/burstcontrol>
- aw620m-macos: <https://github.com/gokceonur/aw620m-macos>
- inzone-mac: <https://github.com/HAK5t0n/inzone-mac>
- zowie-battery: <https://github.com/yleshchuk/zowie-battery>
- ProSettings: <https://prosettings.net/guides/cs2-mouse/>, <https://prosettings.net/guides/valorant-mouse/>
- Notebookcheck on the EC1-DW: <https://www.notebookcheck.net/New-Zowie-teaser-reveals-glossy-white-coating-on-flashy-new-wireless-gaming-mouse.1110748.0.html>
