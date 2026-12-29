# HyperX Universal Mouse Protocol Specification

Driver: `crates/drivers/driver-hyperx`.

**Hardware status:** AgnoPeriph has not tested this protocol on a real mouse. The driver is checked against a simulated device (`VirtualHidDevice`) only.

## 1. USB HID Identity

VID `0x03F0`. Numbered output and input reports of 64 bytes; the command is the report ID.

| PID | Model | Connection | Usage page : usage |
| --- | --- | --- | --- |
| `0AB8` / `0BB8` | Pulsefire Haste 2 S | wired / receiver | `FF90:FF00` |
| `0D97` / `0F98` | Pulsefire Haste 2 Wireless | wired / receiver | `FF00:0001` |

## 2. Framing

`[cmd, sub, payload…]` without a checksum. A read reply starts with `[cmd+1, sub]`. A write is acknowledged with `[FF, 01, …]`, where bytes 14 and 15 repeat the command and byte 16 is the status (0 = accepted). DPI is `dpi / 50 - 1`, little-endian: 800 DPI is `0F 00`.

## 3. Read Commands

| Bytes | Payload of the reply |
| --- | --- |
| `10 01` | Device information; firmware is four BCD digits in bytes 41 and 42 |
| `32 02 00` | `[rate, enabled_mask, active_slot, 5 x {dpi_lo, dpi_hi, r, g, b}]` |
| `36 02 00` | `[angle_snapping, angle, has_angle, lift_off, motion_sync]` |
| `50 02` | `[percent, state, _, _, mv_lo, mv_hi]` |
| `52 01` | `1` when the mouse is connected to the receiver |

Rates: `40`=125, `20`=250, `10`=500, `08`=1000 Hz.

## 4. Write Commands

| Bytes | Payload |
| --- | --- |
| `32 01` | `[01, 00]` (onboard slot) and the whole DPI table |
| `36 01` | `[01, 00]` and the whole sensor block |

The angle is signed, -30 to 30 degrees. It is in use only while `has_angle` is `1`, so the driver writes both bytes together and clears `has_angle` for 0 degrees.

The driver reads the full block, changes one field and writes it back. `12 01` resets the mouse. The validator blocks it.

## 5. Evidence

- `OpenMouse-Project/mouse-protocol` (commit `f9aa90b`): `src/hyperx/universal.ts`, `src/hyperx/index.ts`.
- `PMarinov1994/ngenuity-linux-cli` (MIT) also supports the Haste 2 family. Its source was not compared line by line with this document.
- Sensor angle, `OpenMouse-Project/mouse-protocol` (commit `ef29e64`): `src/hyperx/universal.ts` (`hyperxUniversalDecodeSensor`, `hyperxUniversalEncodeSensor`).
