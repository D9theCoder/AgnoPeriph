# XVI Page/Command Shared Protocol Specification

Driver: `crates/drivers/driver-xvi`. The WLmouse driver uses the same frame builder.

**Hardware status:** AgnoPeriph has not tested this protocol on a real mouse. The driver is checked against a simulated device (`VirtualHidDevice`) only.

## 1. USB HID Identity

| VID | Brands |
| --- | --- |
| `0x373E`, `0x37B0` | Lamzu Aurora mice (Maya, Inca, Thorn, Tachi, Orcus, LX11…), CRDRAKO, LunaFury, Attack Shark R5/R6/R8, RAWM, Vancer, Unius |
| `0x3662` | Pwnage |
| `0x3770` | Hitscan |
| `0x33E4` | G-Wolves (older short frame) |
| `0x258A` | Glorious O2 / D2 Pro |

All PIDs, with wired and receiver interfaces listed separately, are in `crates/drivers/driver-xvi/src/catalog.rs`. Usage page `0xFFFF` or `0xFF00`. Feature report without a report ID, 64 bytes (65 in the `hidapi` buffer).

## 2. Framing

There is no checksum. Request: `[00, 00, target, length, page, cmd, args…]`. The reply repeats page and command and carries a status in byte 0: `A1` ok, `A0` pending, `A3` busy, `A2` unsupported, `02` or `A4` mouse asleep. DPI values are big-endian.

Example, write stages 800 and 1600 on profile 1 (target `02`): `00 00 02 0A 01 01 01 02 03 20 03 20 06 40 06 40`.

G-Wolves short frame: `[00, length, cmd, is_wireless, args…]`; the reply repeats the command in byte 2.

## 3. Read Commands

A read is the write command with the top bit set.

| Page | Cmd | Reply data |
| --- | --- | --- |
| `00` | `81` / `83` / `85` | Firmware / battery / active profile |
| `00` | `88` | Debounce |
| `01` | `80` / `81` / `82` | Report rate / DPI stages `[profile, count, {x, y}…]` / active stage |
| `01` | `84` / `88` / `89` / `8A` | Angle snapping / lift-off / Motion Sync / ripple control |

## 4. Write Commands

| Page | Cmd | Setting |
| --- | --- | --- |
| `00` | `08` | Debounce |
| `01` | `00` / `01` / `02` | Report rate / DPI stages / active stage |
| `01` | `04` / `08` / `09` / `0A` | Angle snapping / lift-off / Motion Sync / ripple control |

Short frame: `02` report rate, `05` debounce, `06` lift-off, `07` angle snapping, `11` Motion Sync.

The validator blocks every other write. Limits on purpose:

- **G-Wolves:** the active stage has no documented write, so the driver refuses it.
- **Glorious:** the settings cannot be read back, so the driver offers battery and firmware only.

## 5. Evidence

- `OpenMouse-Project/mouse-protocol` (commit `f9aa90b`): `src/lamzu/index.ts`, `src/lamzu/lunafury.ts`, `src/wlmouse`, `src/hitscan`, `src/pwnage`, `src/rawm`, `src/gwolves/index.ts`, `src/glorious-core2/index.ts`.
- `qu1ncky/BatteryTray`: battery command of the Aurora generation.
