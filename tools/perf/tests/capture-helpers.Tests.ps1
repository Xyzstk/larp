<#
.SYNOPSIS
  Regression test for capture-helpers.ps1. Writes only to a fresh temporary folder; needs no
  game, GPU, PresentMon or elevation.

  powershell -NoProfile -ExecutionPolicy Bypass -File tools\perf\tests\capture-helpers.Tests.ps1
#>
$ErrorActionPreference = 'Stop'
. (Join-Path (Split-Path $PSScriptRoot) 'capture-helpers.ps1')

$dir = Join-Path ([IO.Path]::GetTempPath()) ("capture-helpers-test-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $dir | Out-Null
try {
    # A Compute engine idle at the first sample and busy at the second keeps its column.
    $csv = Join-Path $dir 'system.csv'
    $rows = New-Object 'System.Collections.Generic.List[object]'
    $columns = New-Object 'System.Collections.Generic.List[string]'
    Add-UnionCsvRow -Path $csv -Row ([ordered]@{ time = 't1'; gpu_engine_3D = 10 }) -Rows $rows -Columns $columns
    Add-UnionCsvRow -Path $csv -Row ([ordered]@{ time = 't2'; gpu_engine_3D = 20; gpu_engine_Compute = 5 }) -Rows $rows -Columns $columns
    Add-UnionCsvRow -Path $csv -Row ([ordered]@{ time = 't3'; gpu_engine_Compute = 7 }) -Rows $rows -Columns $columns
    $read = @(Import-Csv -LiteralPath $csv)
    if ($read.Count -ne 3) { throw "expected 3 rows, got $($read.Count)" }
    if (($read[0].PSObject.Properties.Name -join ',') -ne 'time,gpu_engine_3D,gpu_engine_Compute') { throw "header is $($read[0].PSObject.Properties.Name -join ',')" }
    if ($read[0].gpu_engine_Compute -ne '') { throw 'the first row has no Compute value' }
    if ($read[1].gpu_engine_Compute -ne '5') { throw 'a column first seen in the second row is kept' }
    if ($read[2].gpu_engine_Compute -ne '7' -or $read[2].gpu_engine_3D -ne '') { throw 'a row without a known column writes it blank' }

    # PresentMon: a failed start, a killed run and a missing or empty output file.
    $failed = [pscustomobject]@{ HasExited = $true; ExitCode = 5 }
    $running = [pscustomobject]@{ HasExited = $false; ExitCode = $null }
    $killed = [pscustomobject]@{ HasExited = $true; ExitCode = -1 }
    $pmCsv = Join-Path $dir 'presentmon.csv'
    if ((Get-PresentMonProblem $failed $pmCsv) -notmatch 'exited with code 5') { throw 'a failed PresentMon is reported' }
    if ((Get-PresentMonProblem $running $pmCsv) -notmatch 'no frame times') { throw 'a missing output file is reported' }
    New-Item -ItemType File -Path $pmCsv | Out-Null
    if ((Get-PresentMonProblem $running $pmCsv) -notmatch 'no frame times') { throw 'an empty output file is reported' }
    Set-Content -LiteralPath $pmCsv -Value 'Application,ProcessID'
    if ($null -ne (Get-PresentMonProblem $running $pmCsv)) { throw 'a running PresentMon with output is fine' }
    if ($null -ne (Get-PresentMonProblem $killed $pmCsv -Killed $true)) { throw 'the exit code of a PresentMon this run stopped is not a failure' }
    if ((Get-PresentMonProblem $killed $pmCsv) -notmatch 'exited with code -1') { throw 'an unexpected non-zero exit is a failure' }
} finally {
    Remove-Item -LiteralPath $dir -Recurse -Force
}
'all capture-helpers cases passed'
