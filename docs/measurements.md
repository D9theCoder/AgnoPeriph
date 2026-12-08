# Measuring latency, memory and handles

The December 2026 benchmark includes paired Windows release measurements, raw samples,
and commands to reproduce the comparison. [Benchmark report](benchmarks/2026-12-08/README.md)

Manual procedure for [issue #14](https://github.com/D9theCoder/AgnoPeriph/issues/14).
Use the installer built by CI. Before a live HID session, fully exit all vendor apps
(G Hub, ATK HUB, Lamzu software), including their tray processes.

## Timing log

Off by default. Quit AgnoPeriph from its tray menu, then turn the log on with either:

- the environment variable `AGNOPERIPH_TIMING=1`, which also covers sign-in auto start:

  ```powershell
  [Environment]::SetEnvironmentVariable('AGNOPERIPH_TIMING', '1', 'User')
  ```

  Then start AgnoPeriph from the Start menu. Sign out and in if no log appears. Set the value
  to `$null` to turn logging off.

- the `--timing-log` argument, for one run:

  ```powershell
  & "$env:LOCALAPPDATA\Programs\AgnoPeriph\agnoperiph.exe" --timing-log
  ```

  The path above is the per-user install location; an all-users install is under
  `$env:ProgramFiles\AgnoPeriph`.

Read it with:

```powershell
Get-Content "$env:APPDATA\AgnoPeriph\timing.log" -Wait
```

A log over 1 MB is renamed to `timing.old.log` at the next start.

### Lines

Each line is `ts_ms=<unix ms> op=<name> ms=<duration>` followed by `key=value` pairs.

| `op` | Covers |
| --- | --- |
| `refresh` | Enumerating and opening every device (identification only). |
| `load_device` | One device's full read. Devices are read in parallel. |
| `first_device` | From the start of a refresh or dry-run switch until the first device is listed. |
| `full_snapshot` | From the same start until every listed device has been read. |
| `apply` | One setting change, including its read-back. The app sends single edits here. |
| `apply_batch` | Two or more changes applied as one job. |
| `reopen_device` | Closing and reopening a device, including the backoff sleeps. |
| `game_switch` | From the check that detects a game starting or stopping until every automatic switch's writes have settled. |
| `switch_write` | One device: from that detection until its last write for the switch returned. |
| `read_back` | The full read after a profile switch, run once no further switch is queued for the device. |

| Key | Meaning |
| --- | --- |
| `tx` | HID reports sent to the device. This is the round trip count. |
| `rx` | HID reports received, including unrelated ones read while waiting for a reply. |
| `suppressed` | Writes held back by dry-run mode. |
| `wait_ms` | Time spent waiting for a refresh or for this device's earlier operation to finish. Not part of `ms`. |
| `dry_run` | `true` means writes never reached the device. Do not use these as a baseline. |
| `changes`, `change` | Number of changes in a batch, or the kind of a single change. |
| `attempts`, `ok`, `usb_reset` | How a reopen went. |
| `writes`, `ok` (`switch_write`) | Settings changes sent to that device, and whether all of them succeeded. |
| `writes`, `failed`, `deferred` | Switch jobs run, jobs that failed, and devices held back by unsaved edits or a failed read. |
| `devices`, `warned`, `warnings` | Devices listed, devices with a read warning, and warnings of one read. |

Notes:

- Ignore `game_switch` lines with `writes=0` for the baseline. Nothing had to be written,
  because no device has a target or every device was already on its preset.
- Single edits log as `apply`, although the app hands every job to `apply_batch`.
- Calibration polls the keyboard through `apply`, so expect many
  `change=PollCalibrationProgress` lines while calibrating.
- A `reopen_device` line inside an `apply` or `apply_batch` is also counted in the outer
  line's `ms`, `tx` and `rx`.
- Operation lines do not say whether the operation succeeded. Leave out any that the app
  reported an error for.
- `game_switch` excludes the time before a process check notices the game. A check runs every
  1.5 s, and 150 ms after the foreground window changes.
- A profile switch's `apply` or `apply_batch` line, and so `game_switch` and `switch_write`,
  excludes the read-back, which logs as `read_back`. A switch that changes the polling rate or
  extreme mode, or that had to reopen the device, still reads back inside its own line.
- Lines from before the read-back was split off are not comparable with these.
- A device that switches later, because it was loading or had unsaved edits, counts that wait
  in `switch_write`. A device already on its preset logs no `switch_write` line.
- Reports that a driver drains from the input queue before a request are not counted.
- Mock mode (`--mock`) logs `first_device`, `full_snapshot`, `game_switch` and `switch_write` only.
- For startup latency, compare `first_device` with `full_snapshot`. Before progressive
  loading, `refresh` covered the full reads too, so older `refresh` lines are comparable
  with `full_snapshot`, not with the new `refresh`.
- A refresh superseded by a newer one logs no `first_device` or `full_snapshot` line.

## Memory

`scripts\measure.ps1` samples private working set, private bytes, handles, GDI objects and
USER objects of every process named `agnoperiph`. It needs no administrator rights when the
app runs as the same user. If script execution is blocked, run it as
`powershell -ExecutionPolicy Bypass -File .\scripts\measure.ps1`.

1. Quit AgnoPeriph, then start it with `--minimized`. Wait one minute.

   ```powershell
   & "$env:LOCALAPPDATA\Programs\AgnoPeriph\agnoperiph.exe" --minimized
   .\scripts\measure.ps1 -Label after-minimized-start -Csv memory.csv
   ```

2. Open the window from the tray, wait for devices to load, close it, wait one minute.

   ```powershell
   .\scripts\measure.ps1 -Label after-open-close -Csv memory.csv
   ```

The two may differ because the app keeps its DirectX devices after the first open.

## Leak check

Watch private bytes, handles, GDI objects and USER objects for growth that never levels off.
A step up that then stays flat is not a leak.

1. **Window:** open and close it about 50 times. Sample every 10 cycles with
   `-Label window-10`, `window-20` and so on.
2. **Devices:** unplug and replug about 50 times, waiting for the app to notice each change.
   Sample every 10 cycles with `-Label replug-10` and so on.
3. **Overnight:** enable auto switch, leave the app in the tray, and run:

   ```powershell
   .\scripts\measure.ps1 -IntervalSeconds 60 -Csv overnight.csv
   ```

   Stop it with `Ctrl+C` in the morning. Keep the PC from sleeping if you want a continuous
   record.
