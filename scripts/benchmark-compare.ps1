<# Compares two release builds on the same Windows system. Each of the before and
   after directories contains agnoperiph.exe, agnoperiph-cli.exe and background-bench.exe.
   See docs/measurements.md for the build and sampling procedure. #>
param([string]$EvidenceDirectory = 'target/perf-evidence')
$ErrorActionPreference = 'Stop'
$evidence = (Resolve-Path -LiteralPath $EvidenceDirectory).Path
$startup = Join-Path $PSScriptRoot 'benchmark-startup.ps1'
$check = 'backend::benchmark::desktop_background_work'
$variants = 'before', 'after'
# Warm the file cache once per binary and mode. Only the subsequent pairs are recorded.
foreach ($build in $variants) {
    foreach ($visible in @($false, $true)) {
        & $startup -Executable "$evidence/$build/agnoperiph.exe" -Runs 1 -Windowed:$visible | Out-Null
    }
}
$rows = foreach ($pair in 1..7) {
    $order = if ($pair % 2) { $variants } else { 'after','before' }
    $modes = if ($pair % 2) { $false,$true } else { $true,$false }
    foreach ($windowed in $modes) {
        foreach ($build in $order) {
            $sample = & $startup -Executable "$evidence/$build/agnoperiph.exe" -Runs 1 -Windowed:$windowed
            $sample | Select-Object @{n='build';e={$build}},@{n='pair';e={$pair}},mode,
                launch_to_snapshot_ms,refresh_to_snapshot_ms,private_bytes,peak_private_bytes,
                peak_working_set_bytes,cpu_ms,observation_s
        }
    }
}
$rows | Export-Csv "$evidence/startup.csv" -NoTypeInformation
$referenceDevicesAndGames = $null
$timings = foreach ($pair in 1..3) {
    $order = if ($pair % 2) { $variants } else { 'after','before' }
    foreach ($build in $order) {
        $output = & "$evidence/$build/background-bench.exe" $check --exact --ignored --nocapture
        if ($LASTEXITCODE -ne 0) { throw "$build profile failed: $output" }
        $output | Set-Content "$evidence/$build/background-$pair.txt"
        $checks = @($output -match '^(supported_interfaces=|game_count=)')
        if ($checks.Count -ne 2) { throw "Missing benchmark output for $build" }
        if ($null -eq $referenceDevicesAndGames) { $referenceDevicesAndGames = $checks }
        if (Compare-Object $referenceDevicesAndGames $checks -CaseSensitive) {
            throw 'The device or game inventory changed during the comparison.'
        }
        foreach ($line in $output) {
            if ($line -match '^BENCH,([^,]+),(\d+),(\d+),(\d+)$') {
                [pscustomobject]@{build=$build;pair=$pair;operation=$Matches[1];sample=$Matches[2];iterations=$Matches[3];elapsed_ns=$Matches[4]}
            }
        }
    }
}
$timings | Export-Csv "$evidence/background.csv" -NoTypeInformation
$expected = $null
$inventory = foreach ($pair in 0..15) {
    $order = if ($pair % 2) { $variants } else { 'after','before' }
    foreach ($build in $order) {
        $info = [Diagnostics.ProcessStartInfo]::new("$evidence/$build/agnoperiph-cli.exe", '--json list')
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $info.RedirectStandardOutput = $true
        $info.StandardOutputEncoding = [Text.Encoding]::UTF8
        $timer = [Diagnostics.Stopwatch]::StartNew()
        $process = [Diagnostics.Process]::Start($info)
        try {
            $body = $process.StandardOutput.ReadToEnd()
            $process.WaitForExit()
            $timer.Stop()
            if ($process.ExitCode -ne 0) { throw "$build CLI exited with $($process.ExitCode)." }
            $json = $body.Replace("`r`n", "`n").Trim()
            if ($null -eq $expected) { $expected = $json }
            if ($json -cne $expected) { throw 'The physical HID inventory changed.' }
            if ($pair -gt 0) {
                [pscustomobject]@{build=$build;pair=$pair;launch_to_json_ms=$timer.Elapsed.TotalMilliseconds}
            }
        } finally {
            $process.Dispose()
        }
    }
}
$inventory | Export-Csv "$evidence/cli.csv" -NoTypeInformation
