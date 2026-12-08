# Windows desktop performance, December 8, 2026

Installed-game discovery improved **5.95×** on this PC. Both builds found the same eight
games and listed all 28 HID interfaces. Window startup and memory use remained
close to baseline. The measurements fall short of the app-wide 100× speed and 10×
memory goals.

## Latency

| Workload | Before | After |
| --- | ---: | ---: |
| Launch with a window and load both mock devices | 424.35 ms | 422.65 ms |
| Launch in the notification area and load both mock devices | 190.28 ms | 192.27 ms |
| Discover installed games on this PC | 137.56 ms | 23.13 ms |
| Check an unchanged HID inventory between full scans | 39.54 ms | 0.103 µs |
| Capture process names for automatic game switching | 8.63 ms | 8.71 ms |
| Launch the CLI, enumerate all real HID interfaces and emit JSON | 63.28 ms | 62.18 ms |

The biggest cost inside game discovery was the Steam library walk. In a separate
three-pass diagnostic, its median fell from 132.4 ms to 13.4 ms for the same three
Steam games. The previous walk asked Windows for metadata on every path, saved every
candidate executable and sorted them. The revised walk uses the type returned by
directory enumeration, follows directory links as before, and retains the largest
eligible candidate as it goes. The first candidate still wins a size tie.

The periodic HID check used to enumerate the entire bus and match every descriptor on
each tick. It now checks a Windows HID interface notification counter. An arrival or
removal triggers enumeration, and the next tick confirms a topology change. A
reconciliation scan also runs after 60 seconds, on the next eligible tick. If Windows
refuses notification registration, the original polling behavior takes over. The
0.103 µs figure measures the service call on an unchanged inventory between scans.
It excludes timer scheduling, the UI task handoff and physical device I/O.

For window launches in the second comparison, the app's own refresh-to-snapshot span
had a median of 39.0 ms before and 41.6 ms after. Subtracting that span from each
launch measurement left medians of 390.5 ms before and 382.4 ms after. This remainder
includes process and platform startup and the observer's polling delay.

## Process memory

| Windows process counter | Before | After |
| --- | ---: | ---: |
| Tray, private bytes three seconds after readiness | 9.03 MiB | 8.07 MiB |
| Tray, peak private commit | 10.54 MiB | 10.20 MiB |
| Tray, peak working set | 26.60 MiB | 25.87 MiB |
| Window, private bytes three seconds after readiness | 77.16 MiB | 77.22 MiB |
| Window, peak private commit | 80.28 MiB | 80.21 MiB |
| Window, peak working set | 65.98 MiB | 65.80 MiB |

The tray defers registering the eight bundled fonts until its first window opens.
Settled tray private memory fell 10.6%. Windows working set measures resident process
pages, including shared pages. Private commit measures committed private memory.
The counters cover the AgnoPeriph process. Windows accounts for dedicated GPU memory
and child-process memory separately. One MiB is 1,048,576 bytes.

## Sign-in failure

The installed per-user Run command pointed to the existing executable with
`--minimized`, and Windows marked the entry enabled. Three Windows Application Error
events for that installation recorded heap corruption (`0xc0000374`) roughly 63, 122
and 63 seconds after process start, on December 6, 7 and 8 respectively. The saved
dumps contained the installed minimized launch command.

One saved stack points into device refresh, based on the release code and its embedded
refresh strings. The installed binary had no matching application symbols. The previous
Windows HID backend used thread-scoped cancellation and freed its buffers during close.
AgnoPeriph can start a read on one worker and close the handle on another. The new HID
backend requests cancellation across threads and waits for outstanding requests it
cancels before releasing their buffers. Windows detected heap corruption later in the
process. The original corrupting operation remains unidentified.

The revised release stayed running for 180 seconds in minimized mock mode with the game
process watcher enabled. Both real HID inventories matched field for field. A sign-in
with the revised binary and the physical peripherals remains unverified.

## Raw measurements

- Each desktop build had 14 fresh launches in each mode across two comparisons. Each
  comparison warmed each mode once, then alternated build order over seven pairs.
  Each process received a fresh temporary config with one enabled game profile and an
  unreachable local update proxy. Readiness required the timing log to report both
  standard mock devices with zero warnings. Window-mode launches constructed the
  native GPUI window with Windows instructed to keep it hidden. Peak counters span process creation through the
  three-second observation. Only series 2 also captured the internal refresh span.
  [Desktop samples](startup.csv)
- Each build had 54 timed batches per background operation. Each batch measured
  32 unchanged HID checks, 8 process snapshots or 1 complete game discovery. The
  table uses the median of elapsed nanoseconds divided by the batch size. The HID
  benchmark seeded the real attached-path set without opening a peripheral for
  protocol I/O. The machine had two matched interfaces. Both builds returned the
  same game names, executable names and paths, with digest `ce4248fcb0ead662`.
  [Background samples](background.csv)
- Each build had 30 fresh CLI launches, with stdout captured and compared after the
  timer stopped. All 28 descriptors, including their ordering and values, were identical.
  [CLI samples](cli.csv)

Windows 11 build 26300, Intel Core i7-13650HX, 20 logical processors, native
`x86_64-pc-windows-msvc`, Rust 1.100.0. Both variants used the locked release
profile with LTO and one codegen unit. The baseline was
`eaa3735c97afa68005f284862808b586e4a5d91b`. The release desktop SHA-256 values were
`c77968f8c44e037066ab07c3ca865f148f8256af403a2fe0fda403890e1746f7` before and
`0de27ece6771dd1da8e77e48fae4353a085559a4c65c57a81ccfff560afd2c0c` after.

## Reproduce on Windows

Run this from the revised repository root in PowerShell. Use a fresh evidence directory
and close any existing **mock** instance before measuring. The real application can
remain running. The benchmark uses the machine's current game and device inventories.

```powershell
$project = (Get-Location).Path
$evidence = (New-Item -ItemType Directory -Path target/reproduce-benchmark).FullName
$original = Join-Path $evidence 'original-source'
$archive = Join-Path $evidence 'original.zip'
git archive --format=zip "--output=$archive" eaa3735c97afa68005f284862808b586e4a5d91b
if ($LASTEXITCODE -ne 0) { throw 'Baseline archive failed' }
Expand-Archive -LiteralPath $archive -DestinationPath $original
# Give the baseline the same ignored test harness.
Copy-Item crates/ui/src/backend/benchmark.rs "$original/crates/ui/src/backend/benchmark.rs"
Add-Content -LiteralPath "$original/crates/ui/src/backend.rs" -Value "`n#[cfg(test)] mod benchmark;"

$trees = @{ before = $original; after = $project }
foreach ($variant in 'before', 'after') {
    $output = (New-Item -ItemType Directory -Path "$evidence/$variant").FullName
    $manifest = Join-Path $trees[$variant] 'Cargo.toml'
    $targetDir = Join-Path $evidence 'cargo'
    foreach ($bin in 'agnoperiph', 'agnoperiph-cli') {
        cargo build --release --locked --manifest-path $manifest --target-dir $targetDir -p $bin --bin $bin
        if ($LASTEXITCODE -ne 0) { throw "$variant $bin build failed" }
        Copy-Item -LiteralPath "$targetDir/release/$bin.exe" -Destination $output
    }
    $records = cargo test --release --locked --manifest-path $manifest --target-dir $targetDir -p agnoperiph --lib --no-run --message-format=json
    if ($LASTEXITCODE -ne 0) { throw "$variant benchmark build failed" }
    $test = $records | ForEach-Object { $_ | ConvertFrom-Json } |
        Where-Object { $_.executable -and $_.target.name -eq 'agnoperiph' -and $_.target.kind -contains 'lib' }
    Copy-Item -LiteralPath $test.executable -Destination "$output/background-bench.exe"
}
& ./scripts/benchmark-compare.ps1 -EvidenceDirectory $evidence
```

The comparison writes three CSV files to the evidence directory. A single build can
also be checked for sustained tray startup with
`./scripts/benchmark-startup.ps1 -Executable "$evidence/after/agnoperiph.exe" -Runs 1 -ObserveSeconds 180`.
