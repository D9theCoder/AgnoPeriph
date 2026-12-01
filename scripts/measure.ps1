<#
.SYNOPSIS
    Samples the memory and handle use of a running AgnoPeriph process.
.DESCRIPTION
    Reports private working set, private bytes, handle count, GDI objects and USER objects.
    Only reads process counters; it never touches the app or any device.
    See docs\measurements.md for the procedure.
.EXAMPLE
    .\scripts\measure.ps1 -Label after-minimized-start -Csv memory.csv
.EXAMPLE
    .\scripts\measure.ps1 -IntervalSeconds 60 -Csv overnight.csv
#>
param(
    # Process name without ".exe".
    [string]$Name = "agnoperiph",

    # Sample one process by ID instead of by name.
    [int]$ProcessId = 0,

    # Seconds between samples. 0 takes a single sample.
    [ValidateRange(0, 86400)]
    [int]$IntervalSeconds = 0,

    # CSV file to append to.
    [string]$Csv = "",

    # Free text stored with each row, such as the step being measured.
    [string]$Label = ""
)

$ErrorActionPreference = "Stop"

if (-not ("AgnoPeriph.Measure" -as [type])) {
    Add-Type -Namespace AgnoPeriph -Name Measure -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll")]
public static extern uint GetGuiResources(System.IntPtr hProcess, uint uiFlags);
'@
}

function Get-Sample {
    param([System.Diagnostics.Process]$Process)

    $counters = Get-CimInstance -ClassName Win32_PerfRawData_PerfProc_Process `
        -Filter "IDProcess = $($Process.Id)"
    if ($null -eq $counters) {
        throw "No performance counters for process $($Process.Id)."
    }

    [pscustomobject]@{
        time             = (Get-Date).ToString("yyyy-MM-dd HH:mm:ss")
        label            = $Label
        pid              = $Process.Id
        private_ws_kb    = [long]($counters.WorkingSetPrivate / 1KB)
        private_bytes_kb = [long]($Process.PrivateMemorySize64 / 1KB)
        handles          = $Process.HandleCount
        # GR_GDIOBJECTS = 0, GR_USEROBJECTS = 1
        gdi_objects      = [AgnoPeriph.Measure]::GetGuiResources($Process.Handle, 0)
        user_objects     = [AgnoPeriph.Measure]::GetGuiResources($Process.Handle, 1)
    }
}

while ($true) {
    if ($ProcessId -ne 0) {
        $processes = @(Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)
    } else {
        $processes = @(Get-Process -Name $Name -ErrorAction SilentlyContinue)
    }

    if ($processes.Count -eq 0) {
        # A long run keeps waiting, so restarting the app does not end the log.
        if ($IntervalSeconds -eq 0) {
            throw "AgnoPeriph is not running."
        }
        Write-Warning "$(Get-Date -Format 'HH:mm:ss') process not found."
    }

    foreach ($process in $processes) {
        try {
            $sample = Get-Sample -Process $process
        } catch {
            # The process can exit between being listed and being read.
            if ($IntervalSeconds -eq 0) {
                throw
            }
            Write-Warning $_.Exception.Message
            continue
        }
        if ($Csv) {
            $sample | Export-Csv -Path $Csv -Append -NoTypeInformation
        }
        $sample | Format-Table -AutoSize | Out-String | Write-Host
    }

    if ($IntervalSeconds -eq 0) {
        break
    }
    Start-Sleep -Seconds $IntervalSeconds
}
