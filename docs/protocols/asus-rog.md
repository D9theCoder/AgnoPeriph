# ASUS ROG / TUF Mouse Protocol Specification

Driver: `crates/drivers/driver-asus`.

**Hardware status:** AgnoPeriph has not tested this protocol on a real mouse. The driver is checked against a simulated device (`VirtualHidDevice`) only.

## 1. USB HID Identity

VID `0x0B05`, usage page `0xFF01`, usage `0x0001`, output and input reports without a report ID, 64 bytes.

| PID | Model | Connection |
| --- | --- | --- |
| `1845` / `18DD` | Gladius II / Gladius II Core | wired |
| `1898` / `1910` | TUF Gaming M5 / M3 | wired |
| `1A88` | Strix Impact III | wired |
| `1A92` / `1A94` | Harpe Ace | wired / receiver |
| `1A70` / `1A72` | Gladius III Wireless | wired / receiver |
| `1B63` / `1B65` | Harpe Ace Mini | wired / receiver |

The shared Omni receiver (`1ACE`) needs its own pairing-slot protocol and is not supported.

## 2. Framing

`[group, command, args…]`, padded with zeros. There is no checksum. The reply repeats the first request bytes. `FF AA` means that the mouse sleeps or refuses the command. Integers are little-endian. DPI is sent as `dpi / step - 1`: 1600 DPI with step 50 is `1F 00`.

## 3. Read Commands

| Bytes | Reply |
| --- | --- |
| `12 00 00` | Firmware; byte 11 is the active stage, counted from 1 |
| `12 04 00` | From byte 4: one word per stage, then report rate, debounce and angle snapping (one word each) |
| `12 04 02` / `12 04 03` | X/Y DPI / colour of each stage |
| `12 06` | Byte 7: lift-off distance |
| `12 07` | Byte 4: percent; byte 9: charging |

The Harpe Ace Mini (`1B63`, `1B65`) has two more values. In the `12 07` reply, byte 5 is the sleep timer, byte 6 the low-battery warning, byte 10 the battery type and byte 11 the charging effect. In the `12 04 00` reply, the angle is the word after angle snapping (signed degrees).

## 4. Write Commands

| Bytes | Effect |
| --- | --- |
| `51 31 field 00 value` | Fields `0..stages` are the DPI stages, `09` is the active stage, and `stages+0/1/2` are report rate, debounce and angle snapping |
| `51 35 FF 00 FF 00 …` | Lift-off distance |
| `51 31 0B 00 lo hi` | Harpe Ace Mini: sensor angle, -20 to 20 degrees. This field number does not move with the stage count |
| `51 37 00 00 sleep 00 warning battery_type charge_effect` | Harpe Ace Mini: power settings |
| `50 03` | Save to the mouse |

Sleep codes: `00`=60, `01`=120, `02`=180, `03`=300, `04`=600 s, `FF`=never. `51 37` replaces the whole power page, so the driver reads it first and sends the other values back.

`51 35` without `FF` starts surface calibration. The validator blocks it.

## 5. Evidence

- `OpenMouse-Project/mouse-protocol` (commit `f9aa90b`): `src/asus/index.ts`, `src/asus/devices.ts`.
- G-Helper (`seerge/g-helper`) also implements this protocol. Its source was not compared line by line with this document.
- Sleep timer and angle, `OpenMouse-Project/mouse-protocol` (commit `ef29e64`): `src/asus/index.ts` (`asusSetPowerConfigRequest`, `asusDecodePowerInfo`, `asusSetAngleTuningRequest`), `src/asus/devices.ts`.
