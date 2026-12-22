# VAXEE Mouse Protocol Specification

Driver: `crates/drivers/driver-vaxee`.

**Hardware status:** AgnoPeriph has not tested this protocol on a real mouse. The driver is checked against a simulated device (`VirtualHidDevice`) only.

## 1. USB HID Identity

VID `0x3057`, usage page `0xFF05`, usage `0x0001`, feature report `0x0E`, 64 bytes with the report ID.

- Receivers: `0005`, `1001`, `1002`, `2001`, `2002`. `1002`, `2001` and `2002` carry rates above 1000 Hz.
- Mice on a cable: `1003`-`1015`. The names are in `crates/drivers/driver-vaxee/src/protocol.rs`.

A receiver reports the PID of its mouse with command `0A`.

## 2. Framing

`[0E, A5, cmd, kind, len, data…]` without a checksum. Kind: `01` read, `02` write, `03` write acknowledgement. The mouse needs about 100 ms for a reply. Until then the report can still hold the previous answer, so the driver compares command and kind.

Example, set 1000 Hz: `0E A5 07 02 01 02`.

## 3. Read Commands

| Cmd | Data |
| --- | --- |
| `01` | Firmware (2 bytes) |
| `02` | Active stage, counted from 1 |
| `04` | `[stage, dpi_lo, dpi_hi]` for the requested stage |
| `05` | Debounce index: 1..5 = 2, 3, 4, 8, 0 ms |
| `07` | Rate: 1..5 = 500, 1000, 2000, 4000, 8000 Hz |
| `08` | Tracking: 1/3 competitive, 2/4 standard, and 3/4 with Motion Sync. PIDs `2002`, `1014` and `1015` send `[mode, motion_sync]` |
| `09` | Lift-off distance |
| `0A` | PID of the mouse |
| `0B` / `10` | Battery in steps of 5 % / charging |

## 4. Write Commands

`02`, `04`, `05`, `07`, `08` and `09`, with the same data. The validator blocks every other write.

## 5. Evidence

- `OpenMouse-Project/mouse-protocol` (commit `f9aa90b`): `src/vaxee/index.ts`, and the measured replies in `src/vaxee/index.test.ts`, which the Rust tests replay.
