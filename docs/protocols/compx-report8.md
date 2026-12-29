# CompX Report-8 Shared Protocol Specification

Driver: `crates/drivers/driver-compx`. The Lamzu Atlantis, Pulsar and ATK/VGN drivers use the same frame builder and keep their own flash maps (see their documents).

**Hardware status:** AgnoPeriph has not tested this protocol on a real mouse. The driver is checked against a simulated device (`VirtualHidDevice`) only.

## 1. USB HID Identity

| VID | PIDs | Brand | Connection |
| --- | --- | --- | --- |
| `0x3554` | see `crates/drivers/driver-compx/src/catalog.rs` | Attack Shark, Scyrox, Zaopin, Redragon M933-ULT, GravaStar, Teevolution, Fantech, Pulsar (`F507`-`F509`) | wired and 2.4 GHz receivers have separate PIDs |
| `0x25A7` | `FA7B` wired, `FA7C` receiver | Pulsar X2 Wireless (Areson bridge) | both |
| `0x046A` | `0332`, `0330`, `3854` | Cherry Xtrfy M64 | both |
| `0x33E4` | see the catalog | G-Wolves mice whose product data says "XVI 0" | both |

Report ID `0x08`, 17 bytes with the report ID. The usage page of each interface is in the catalog. The Areson bridge takes the frame as a **feature** report and answers on **input report `0x09`**; its checksum still counts `0x08`.

Many brands share one receiver PID. The driver reads the customer ID (CID) and model ID (MID) with the handshake command, and `model_for_identity` turns them into a brand and a model. An unknown pair keeps the interface name and the conservative limits.

## 2. Framing and Checksum

`[08, cmd, status, addr_hi, addr_lo, len, data[10], checksum]`. The address is big-endian. All 17 bytes add up to `0x55` (mod 256). Every flash field ends with its own `0x55` checksum.

Example, read 8 bytes at address 12: `08 08 00 00 0C 08 00 00 00 00 00 00 00 00 00 00 31`. `08+08+0C+08 = 24`, and `55-24 = 31`.

## 3. Read Commands

| Cmd | Purpose | Reply |
| --- | --- | --- |
| `0x01` | Handshake | CID and MID |
| `0x03` | Device online (also claims host control on Pulsar, GravaStar, Teevolution, Fantech and Xtrfy) | state |
| `0x04` | Battery | `[percent, charging, mv_hi, mv_lo]` |
| `0x08` | Read flash | `len` bytes at the address |
| `0x0E` | Active profile | profile index |
| `0x12` | Firmware | `[major, minor]` |

## 4. Write Commands

| Cmd | Purpose |
| --- | --- |
| `0x07` | Write flash |
| `0x0F` | Select profile |

| Flash address | Field |
| --- | --- |
| 0 | Report rate: `08`=125, `04`=250, `02`=500, `01`=1000, `10`=2000, `20`=4000, `40`=8000 Hz |
| 2 / 4 | DPI stage count / active stage |
| 10 | Lift-off distance |
| 12 | DPI stages, 4 bytes each: `[x_low, y_low, flags, checksum]` |
| 169 | Debounce (ms) |
| 171 / 175 / 177 | Motion Sync / angle snapping / ripple control |
| 173 / 183 | Sleep timer / performance time, in steps of 10 s |
| 189 / 191 | Sensor angle (signed degrees, -30 to 30) / `1` = angle in use |
| 96 (`0x60`) | Button table, 4 bytes per button (section 5) |
| 6912 | DPI stages of PAW3955 mice, 6 bytes each |

DPI encodings: `dpi / 50 - 1` in ten bits; the same with a doubling flag from 30,100; PAW3955 in 18 bits with doubling from 42,002; OM76 in three bands (10, 100 and 200 DPI steps).

The sleep byte is not in the same place for every brand. The driver offers the timer only where the brand's own code shows the address:

| Brand | Address read and written | Values (s) |
| --- | --- | --- |
| Redragon M933-ULT | 173 | 10, 30, 60, 300, 600, 1800 |
| Teevolution | 173 | 10, 30, 60, 120, 300, 600, 1800 |
| GravaStar | 173 | 10, 30, 60, 120, 180, 300, 600, 900 |
| Scyrox, Attack Shark | 173, with the same value at 183 | 10, 30, 60, 300, 600, 1800 |
| Fantech | 173, with the same value at 183 | 10, 30, 60, 120, 300, 600, 1800 |
| Pulsar on Nordic receivers | 183 | 10, 30, 60, 120, 300, 600, 1800 |

Only Scyrox and Attack Shark mice offer the sensor angle.

The exact list for each model is in `crates/drivers/driver-compx/src/catalog.rs`. Other brands have no sleep setting.

The validator blocks every other command. Pairing, factory reset, upgrade and unpair stay blocked.

## 5. Buttons

The table starts at flash `0x60`. Each button has one record of 4 bytes: `[class, value_lo, value_hi, checksum]`. The four bytes add up to `0x55`.

| Slot | Address | Button |
| --- | --- | --- |
| 0 / 1 / 2 | `60` / `64` / `68` | Left / right / wheel click |
| 3 / 4 / 5 | `6C` / `70` / `74` | Back / forward / DPI button |
| 6 / 7 | `78` / `7C` | Right side, back / front (ambidextrous Pulsar models only) |

| Class | Values |
| --- | --- |
| `00` | Disabled |
| `01` | `01` left, `02` right, `04` middle, `08` back, `10` forward |
| `02` | `01` DPI cycle, `02` DPI up, `03` DPI down |
| `03` | `01` wheel left, `02` wheel right |
| `0B` | `01` wheel up, `02` wheel down |

Example, disable the back button: `08 07 00 00 6C 04 00 00 00 55 00 00 00 00 00 00 81`. `08+07+6C+04+55 = D4`, and `55-D4 = 81`.

Shortcuts and macros keep their data in another flash area. The driver shows them as "other" and does not write them. It reads the table before a write, refuses a change that leaves no left click, and reads the record back after the write.

## 6. Evidence

- `OpenMouse-Project/mouse-protocol` (commit `f9aa90b`): `src/compx/codec.ts` (frame, checksum, flash map), `src/compx/x3-config.ts`, `x11-config.ts`, `x11-dpi.ts`, `paw3395-config.ts`, `src/scyrox`, `src/zaopin`, `src/redragon`, `src/teevolution`, `src/fantech`, `src/gwolves`, `src/drivers/attackshark`, `src/drivers/gravastar`.
- `crates/drivers/driver-compx/fixtures/dpi-vectors.txt`: DPI records produced by running OpenMouse's own encoders. The tests compare them with the Rust encoders.
- Known gap: the reference has no lift-off codes for Attack Shark mice on this protocol, so the driver does not offer that setting for them.
- Sleep timer, angle and buttons, `OpenMouse-Project/mouse-protocol` (commit `ef29e64`): `src/teevolution/index.ts`, `src/scyrox/index.ts`, `src/drivers/lamzu-atlantis/hid.ts`, `src/drivers/attackshark/compx-hid.ts`, `src/drivers/gravastar/hid.ts`, `src/drivers/gwolves/hid.ts`, `src/drivers/pulsar/pulsar-hid.ts` and `model-names.ts`.
