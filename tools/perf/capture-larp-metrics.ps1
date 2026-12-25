<#
.SYNOPSIS
  Samples system / GPU / per-thread metrics while larp.exe runs, into CSV files.

.DESCRIPTION
  Read-only: installs nothing, changes no setting, does not touch the game or larp.exe.
  Every -IntervalS seconds it writes one row to <OutDir>\system.csv with:
    - nvidia-smi: GPU util, memory-controller util, SM/mem clocks, board power, temperature,
      VRAM used, PCIe gen/width now, and the active clock-throttle reasons bitmask
    - Windows counters: GPU engine utilization of larp.exe split by engine type (3D, Compute,
      Copy) - Task Manager's "GPU %" shows only the busiest single engine - committed bytes,
      commit limit, available RAM, hard page faults (Pages Input/sec), paging-file usage,
      and per-logical-core CPU %
  and one row per busy thread to <OutDir>\threads.csv (CPU % of ONE core per thread, so a
  value near 100 means that thread alone is saturated - the usual reason a "24% CPU"
  process can still be CPU-bound).
  nvidia-smi reads only the card -GpuIndex (default 0), so a second adapter cannot shift the
  columns. If a PresentMon 2.x console build is given with -PresentMon, or PresentMon.exe is
  on PATH, it is started alongside, writing <OutDir>\presentmon.csv; it is not downloaded.

.EXAMPLE
  # start the game, get into the world, then:
  powershell -NoProfile -ExecutionPolicy Bypass -File tools\perf\capture-larp-metrics.ps1 -DurationS 90 -OutDir .\larp-capture\baseline
#>
param(
    [int]$DurationS = 90,
    [double]$IntervalS = 1,
    [string]$OutDir = (Join-Path (Get-Location) ("larp-capture-" + (Get-Date -Format 'yyyyMMdd-HHmmss'))),
    [string]$ProcessName = 'larp',
    # The process to watch when several match -ProcessName. Default: the largest working set.
    [int]$ProcessId = 0,
    [int]$TopThreads = 12,
    # nvidia-smi index of the card larp runs on (`nvidia-smi -L` lists them).
    [int]$GpuIndex = 0,
    # A PresentMon 2.x console executable; default: PresentMon.exe if it is on PATH.
    [string]$PresentMon = ''
)

$ErrorActionPreference = 'Stop'
if (Test-Path -LiteralPath $OutDir) { throw "$OutDir already exists: choose a new -OutDir" }
$proc = if ($ProcessId) { Get-Process -Id $ProcessId -ErrorAction SilentlyContinue }
        else { Get-Process $ProcessName -ErrorAction SilentlyContinue | Sort-Object WorkingSet64 -Descending | Select-Object -First 1 }
if (-not $proc) { throw "no process to watch (-ProcessId $ProcessId, -ProcessName '$ProcessName'): start the game first" }
$larpPid = $proc.Id
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path -LiteralPath $OutDir).ProviderPath
$cores = [Environment]::ProcessorCount
"capturing pid $larpPid for $DurationS s every $IntervalS s into $OutDir"

. (Join-Path $PSScriptRoot 'native-output.ps1')
. (Join-Path $PSScriptRoot 'capture-helpers.ps1')
$smi = (Get-Command nvidia-smi -CommandType Application -ErrorAction SilentlyContinue).Source
$smiFields = 'utilization.gpu,utilization.memory,clocks.sm,clocks.mem,power.draw,temperature.gpu,memory.used,pcie.link.gen.current,pcie.link.width.current,clocks_event_reasons.active'

$pm = $null
$pmKilled = $false
$pmCsv = Join-Path $OutDir 'presentmon.csv'
$pmExe = if ($PresentMon) { (Resolve-Path -LiteralPath $PresentMon).ProviderPath } else { (Get-Command PresentMon.exe -CommandType Application -ErrorAction SilentlyContinue).Source }
if ($pmExe) {
    # --stop_existing_session: a PresentMon killed earlier leaves its ETW session behind,
    # and the next start would fail on it.
    $pm = Start-Process -FilePath $pmExe -PassThru -WindowStyle Hidden -ArgumentList @(
        '--process_id', $larpPid, '--output_file', ('"' + $pmCsv + '"'), '--timed', $DurationS, '--terminate_after_timed',
        '--no_console_stats', '--stop_existing_session')
    # Windows PowerShell reads the exit code only through a handle taken while the process runs.
    $null = $pm.Handle
    # Without elevation or Performance Log Users membership it exits at once.
    Start-Sleep -Seconds 1
    if ($pm.HasExited -and $pm.ExitCode -ne 0) {
        "PresentMon failed to start (exit code $($pm.ExitCode)): no frame times; it needs an elevated prompt or membership of the Performance Log Users group"
        $pm = $null
    } else { "PresentMon started: $pmExe" }
} else { "PresentMon.exe not given and not on PATH: skipped (frame times still come from play.log)" }

# The "\GPU Engine(*)\Utilization Percentage" counter path is localized (it fails on a
# German or Portuguese Windows); its WMI class has the same instances under fixed names.
$captureCompleted = $false
try {
# WQL treats plain underscores as single-character wildcards.
$gpuFilter = "Name LIKE 'pid[_]$($larpPid)[_]%'"

$sysCsv = Join-Path $OutDir 'system.csv'
$thrCsv = Join-Path $OutDir 'threads.csv'
$prevThreads = @{}
$sysRows = New-Object 'System.Collections.Generic.List[object]'
$sysColumns = New-Object 'System.Collections.Generic.List[string]'
$prevAt = Get-Date
foreach ($t in (Get-Process -Id $larpPid).Threads) { try { $prevThreads[$t.Id] = $t.TotalProcessorTime.TotalMilliseconds } catch {} }

$end = (Get-Date).AddSeconds($DurationS)
while ((Get-Date) -lt $end) {
    Start-Sleep -Milliseconds ([int]($IntervalS * 1000))
    $now = Get-Date
    $row = [ordered]@{ time = $now.ToString('o') }

    if ($smi) {
        # Read all of it before taking the first line: cutting the pipeline short would stop
        # nvidia-smi early and leave a failing exit code.
        $smiResult = Invoke-NativeOutput $smi @('-i', $GpuIndex, "--query-gpu=$smiFields", '--format=csv,noheader,nounits')
        if ($smiResult.ExitCode -ne 0) {
            $line = $smiResult.Output | Select-Object -First 1
            # A driver reset, a wrong -GpuIndex or a field this driver lacks: say it once and
            # leave the smi_ columns out instead of writing its error text into them.
            "nvidia-smi failed (exit $($smiResult.ExitCode)): $line; GPU columns from nvidia-smi are left out"
            $smi = $null
        } else {
            $line = $smiResult.Output | Where-Object { $_ -is [string] } | Select-Object -First 1
            $v = "$line" -split ',\s*'
            $names = $smiFields -split ','
            for ($i = 0; $i -lt $names.Count; $i++) { $row["smi_" + ($names[$i] -replace '\.', '_')] = $v[$i] }
        }
    }

    # Performance-counter paths are localized (a pt-BR Windows names them in Portuguese),
    # so memory and CPU come from the locale-independent WMI perf classes instead.
    $mem = Get-CimInstance Win32_PerfFormattedData_PerfOS_Memory -ErrorAction SilentlyContinue
    if ($mem) {
        $row.commit_used_mb = [int]($mem.CommittedBytes / 1MB)
        $row.commit_limit_mb = [int]($mem.CommitLimit / 1MB)
        $row.ram_available_mb = [int]$mem.AvailableMBytes
        $row.hard_faults_pages_s = [int]$mem.PagesInputPersec
        $row.all_faults_s = [int]$mem.PageFaultsPersec
    }
    foreach ($cpu in (Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -ErrorAction SilentlyContinue)) {
        $row["cpu_" + $cpu.Name] = [int]$cpu.PercentProcessorTime
    }
    $eng = @{}
    foreach ($s in (Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine -Filter $gpuFilter -ErrorAction SilentlyContinue)) {
        if ($s.Name -match 'engtype_(\w+)') { $eng[$Matches[1]] = [math]::Max([double]$eng[$Matches[1]], [double]$s.UtilizationPercentage) }
    }
    foreach ($k in $eng.Keys) { $row["gpu_engine_$k"] = [math]::Round($eng[$k], 1) }

    $p = Get-Process -Id $larpPid -ErrorAction SilentlyContinue
    if (-not $p) { "larp.exe exited"; break }
    $row.larp_private_mb = [int]($p.PrivateMemorySize64 / 1MB)
    $row.larp_working_set_mb = [int]($p.WorkingSet64 / 1MB)
    $elapsedMs = ($now - $prevAt).TotalMilliseconds
    $busy = foreach ($t in $p.Threads) {
        try {
            $ms = $t.TotalProcessorTime.TotalMilliseconds
            $before = $prevThreads[$t.Id]; $prevThreads[$t.Id] = $ms
            if ($null -ne $before) { [pscustomobject]@{ time = $row.time; tid = $t.Id; core_pct = [math]::Round(100 * ($ms - $before) / $elapsedMs, 1); priority = $t.PriorityLevel; state = $t.ThreadState } }
        } catch {}
    }
    $busy = @($busy | Sort-Object core_pct -Descending | Select-Object -First $TopThreads)
    $row.larp_cpu_cores_used_top = [math]::Round(($busy | Measure-Object core_pct -Sum).Sum / 100, 2)
    $row.larp_hottest_thread_pct = if ($busy.Count) { $busy[0].core_pct } else { 0 }
    $prevAt = $now

    Add-UnionCsvRow -Path $sysCsv -Row $row -Rows $sysRows -Columns $sysColumns
    $busy | Export-Csv -Append -NoTypeInformation -Encoding UTF8 $thrCsv -Force
    "{0:HH:mm:ss}  gpu {1}%  3D {2}%  compute {3}%  {4} W  hottest thread {5}%  commit {6}/{7} MB  hard faults {8}/s" -f $now, $row.smi_utilization_gpu, $row.gpu_engine_3D, $row.gpu_engine_Compute, $row.smi_power_draw, $row.larp_hottest_thread_pct, $row.commit_used_mb, $row.commit_limit_mb, $row.hard_faults_pages_s
}
$captureCompleted = (Get-Date) -ge $end
}
finally {
    if ($pm -and -not $pm.HasExited) {
        if (-not ($captureCompleted -and $pm.WaitForExit(10000))) {
            $pmKilled = $true
            try { $pm.Kill() } catch {}
            try { $pm.WaitForExit(5000) | Out-Null } catch {}
            "PresentMon stopped early; its ETW session may remain until the next capture stops it (--stop_existing_session)"
        }
    }
}
if ($pm) {
    $pmProblem = Get-PresentMonProblem $pm $pmCsv -Killed $pmKilled
    if ($pmProblem) { Write-Warning $pmProblem }
}
"done: $sysCsv, $thrCsv"
