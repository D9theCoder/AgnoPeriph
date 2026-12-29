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
| `00` | `87` | Sleep timer `[profile, seconds_hi, seconds_lo]` |
| `01` | `80` / `81` / `82` | Report rate / DPI stages `[profile, count, {x, y}…]` / active stage |
| `01` | `84` / `88` / `89` / `8A` | Angle snapping / lift-off / Motion Sync / ripple control |
| `01` | `94` | Sensor angle `[profile, degrees]`, signed (LunaFury and Hitscan) |
| `03` | `80` | One button (section 6) |

## 4. Write Commands

| Page | Cmd | Setting |
| --- | --- | --- |
| `00` | `08` | Debounce |
| `00` | `07` | Sleep timer. `FFFF` = never. The firmware can also report `0` or `FF00` for never |
| `01` | `00` / `01` / `02` | Report rate / DPI stages / active stage |
| `01` | `04` / `08` / `09` / `0A` | Angle snapping / lift-off / Motion Sync / ripple control |
| `01` | `14` | Sensor angle, -30 to 30 degrees |
| `03` | `00` | One button (section 6) |

Short frame: `02` report rate, `05` debounce, `06` lift-off, `07` angle snapping, `11` Motion Sync.

The validator blocks every other write. Limits on purpose:

- **G-Wolves:** the active stage has no documented write, so the driver refuses it.
- **Glorious:** the settings cannot be read back, so the driver offers battery and firmware only.

## 5. Evidence

- `OpenMouse-Project/mouse-protocol` (commit `f9aa90b`): `src/lamzu/index.ts`, `src/lamzu/lunafury.ts`, `src/wlmouse`, `src/hitscan`, `src/pwnage`, `src/rawm`, `src/gwolves/index.ts`, `src/glorious-core2/index.ts`.
- `qu1ncky/BatteryTray`: battery command of the Aurora generation.

## 6. Buttons

The LunaFury and Hitscan mice, and the WLmouse Beast X V2, use these records. The other brands have no documented record, so the driver offers no buttons for them.

- Read `03 80`: `[profile, button, 0, FF, 0A]`. The reply is `[profile, button, 0, function, size, data…]`.
- Write `03 00`: `[profile, button, 0, function, size, data…]`.

Button numbers: `1` left, `2` right, `3` wheel click, `4` back, `5` forward, `14` DPI button. The left button is not offered on LunaFury and Hitscan, because their own software protects it.

| Function | Data |
| --- | --- |
| `00` | None: disabled |
| `01` | `01` left, `02` right, `03` middle, `04` back, `05` forward, `10` wheel up, `11` wheel down |
| `04` | `[modifiers, key]`, a USB keyboard key |
| `05` | `[usage_hi, usage_lo]`, a USB consumer key such as `00 E9` (volume up) |
| `07` | `01` DPI up, `02` DPI down, `06` DPI cycle |

Example, back button to volume up on profile 1 (target `02`): `00 00 02 07 03 00 01 04 00 05 02 00 E9`.

A longer record is a macro. The driver shows it as "other" and does not change it.

Evidence, `OpenMouse-Project/mouse-protocol` (commit `ef29e64`): `src/lamzu/index.ts`, `src/lamzu/lunafury.ts`, `src/hitscan/xvi.ts`, `src/hitscan/xvi-inputs.ts`, `src/pwnage/index.ts` (sleep timer), `src/wlmouse/beast-x-v2.ts`.
