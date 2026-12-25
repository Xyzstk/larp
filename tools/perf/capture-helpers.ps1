<#
.SYNOPSIS
  Helpers of capture-larp-metrics.ps1 that its regression test (tests\capture-helpers.Tests.ps1)
  can run without a game, a GPU or PresentMon.
#>

# Appends one row to a CSV whose columns are the union of every row's. Export-Csv -Append keeps
# the header of the first row and drops properties that are not in it, so a column that first
# appears later (a GPU engine that was idle at first, a counter query that failed once) would be
# lost for the whole run. $Rows and $Columns are the caller's lists, kept across calls: when a
# row brings a new column, the file is written again from $Rows with the wider header.
function Add-UnionCsvRow {
    param(
        [Parameter(Mandatory)][string]$Path,
        [Parameter(Mandatory)][System.Collections.IDictionary]$Row,
        [Parameter(Mandatory)][AllowEmptyCollection()][System.Collections.Generic.List[object]]$Rows,
        [Parameter(Mandatory)][AllowEmptyCollection()][System.Collections.Generic.List[string]]$Columns
    )
    $added = $false
    foreach ($k in $Row.Keys) {
        if (-not $Columns.Contains([string]$k)) { $Columns.Add([string]$k); $added = $true }
    }
    $Rows.Add([pscustomobject]$Row)
    $names = $Columns.ToArray()
    $fixed = { param($r) $o = [ordered]@{}; foreach ($n in $names) { $o[$n] = $r.$n }; [pscustomobject]$o }
    if ($added -and $Rows.Count -gt 1) {
        $Rows | ForEach-Object { & $fixed $_ } | Export-Csv -NoTypeInformation -Encoding UTF8 -LiteralPath $Path
    } else {
        & $fixed $Rows[$Rows.Count - 1] | Export-Csv -Append -NoTypeInformation -Encoding UTF8 -LiteralPath $Path
    }
}

# What went wrong with a PresentMon this run started, or $null. $Killed: this run stopped it
# (the capture ended early or failed), so its exit code says nothing.
function Get-PresentMonProblem {
    param([Parameter(Mandatory)]$Process, [Parameter(Mandatory)][string]$Csv, [bool]$Killed = $false)
    if (-not $Killed -and $Process.HasExited -and $Process.ExitCode -ne 0) {
        return "PresentMon exited with code $($Process.ExitCode); it needs an elevated prompt or membership of the Performance Log Users group"
    }
    if (-not (Test-Path -LiteralPath $Csv) -or (Get-Item -LiteralPath $Csv).Length -le 0) {
        return "PresentMon wrote no frame times to $Csv"
    }
    $null
}
