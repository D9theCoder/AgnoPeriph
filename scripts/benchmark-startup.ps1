<# Measures fresh desktop launches with the two standard mock peripherals.
   A separate APPDATA directory keeps the real config and timing log out of the run. #>
param(
    [Parameter(Mandatory)][string]$Executable,
    [ValidateRange(1, 100)][int]$Runs = 7,
    [ValidateRange(2, 3600)][int]$ObserveSeconds = 3,
    [switch]$Windowed
)
$ErrorActionPreference = 'Stop'
$binary = (Resolve-Path -LiteralPath $Executable).Path
$root = Join-Path ([IO.Path]::GetTempPath()) ("agno-startup-" + [guid]::NewGuid())
$arguments = if ($Windowed) { '--mock --timing-log' } else { '--mock --minimized --timing-log' }
$mode = if ($Windowed) { 'window' } else { 'tray' }
$config = '{"auto_switch_enabled":true,"game_profiles":[{"id":"benchmark","name":"Benchmark","exe_name":"agnoperiph-benchmark-game.exe","exe_path":"","enabled":true,"device_targets":{}}]}'
try {
    foreach ($run in 1..$Runs) {
        $runRoot = Join-Path $root $run
        $configDir = [IO.Directory]::CreateDirectory((Join-Path $runRoot 'AgnoPeriph'))
        [IO.File]::WriteAllText((Join-Path $configDir.FullName 'config.json'), $config)
        $log = Join-Path $configDir.FullName 'timing.log'
        $info = [Diagnostics.ProcessStartInfo]::new($binary, $arguments)
        $info.UseShellExecute = $false
        $info.WindowStyle = 'Hidden'
        $info.EnvironmentVariables['APPDATA'] = $runRoot
        # Make the optional update check fail locally at the same cost for both binaries.
        $info.EnvironmentVariables['HTTPS_PROXY'] = 'http://127.0.0.1:1'
        $info.EnvironmentVariables['NO_PROXY'] = ''
        $timer = [Diagnostics.Stopwatch]::StartNew()
        $process = [Diagnostics.Process]::Start($info)
        try {
            $body = ''
            do {
                if ($process.HasExited) { throw "Benchmark process exited early ($($process.ExitCode)). Close any other mock instance before running." }
                if ($timer.Elapsed.TotalSeconds -gt 30) { throw 'Timed out waiting for the mock snapshot.' }
                if ([IO.File]::Exists($log)) {
                    $file = [IO.File]::Open($log, 'Open', 'Read', 'ReadWrite')
                    $reader = [IO.StreamReader]::new($file)
                    try { $body = $reader.ReadToEnd() } finally { $reader.Dispose() }
                }
                $ready = $body -match '(?m) op=full_snapshot ms=(?<refresh>[0-9.]+)\b[^\r\n]* devices=2 warned=0\b'
                if (!$ready) { [Threading.Thread]::Sleep(2) }
            } until ($ready)
            $readyMs = $timer.Elapsed.TotalMilliseconds
            $refreshMs = [double]::Parse($Matches.refresh, [Globalization.CultureInfo]::InvariantCulture)
            [Threading.Thread]::Sleep($ObserveSeconds * 1000)
            $process.Refresh()
            if ($process.HasExited) { throw "Benchmark process exited during observation ($($process.ExitCode))." }
            [pscustomobject]@{
                run = $run
                mode = $mode
                launch_to_snapshot_ms = [math]::Round($readyMs, 3)
                refresh_to_snapshot_ms = $refreshMs
                private_bytes = $process.PrivateMemorySize64
                peak_private_bytes = $process.PeakPagedMemorySize64
                peak_working_set_bytes = $process.PeakWorkingSet64
                cpu_ms = $process.TotalProcessorTime.TotalMilliseconds
                observation_s = $ObserveSeconds
            }
        } finally {
            if (!$process.HasExited) { $process.Kill(); $process.WaitForExit() }
            $process.Dispose()
        }
    }
} finally {
    # Only remove files made by this invocation.
    $tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
    if ((Split-Path -Parent $root) -eq $tempRoot -and
        (Split-Path -Leaf $root) -match '^agno-startup-[0-9a-f-]{36}$') {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
