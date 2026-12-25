<#
.SYNOPSIS
  The elevated half of profile-larp-cpu.ps1: starts samply on one process, waits, and stops
  only what it started. Run by profile-larp-cpu.ps1 through an administrator prompt; the
  paths arrive as -File parameters, never pasted into script text.

.DESCRIPTION
  The "NT Kernel Logger" session is stopped only when it is provably this run's: it must log
  to -Etl, a file in the fresh output folder this run chose (kernel-session.ps1 holds the
  rule and tests\kernel-session.Tests.ps1 replays the races). If another tool holds the
  session before, during or after the recording, it is left running and the run reports an
  incomplete trace.
#>
param(
    [Parameter(Mandatory)][string]$Samply,
    [Parameter(Mandatory)][int]$ProcessId,
    [Parameter(Mandatory)][int]$RateHz,
    [Parameter(Mandatory)][int]$DurationS,
    [Parameter(Mandatory)][string]$Out,
    [Parameter(Mandatory)][string]$Etl,
    [Parameter(Mandatory)][string]$Log
)
$ErrorActionPreference = 'Continue'
. (Join-Path $PSScriptRoot 'kernel-session.ps1')
Start-Transcript -LiteralPath $Log -Force | Out-Null
try {
    Import-Module EventTracingManagement -ErrorAction Stop
    # Quote each argument for the command line (a path may contain spaces or apostrophes;
    # Windows paths cannot contain a double quote).
    $argv = @('record', '-p', "$ProcessId", '-r', "$RateHz", '-s', '-o', "`"$Out`"")
    $getSession = { Get-EtwTraceSession -Name $script:KernelSessionName -ErrorAction SilentlyContinue }
    $r = Invoke-ScopedKernelRecording -Etl $Etl -DurationS $DurationS `
        -GetSession $getSession `
        -StopSession { Stop-EtwTraceSession -Name $script:KernelSessionName -ErrorAction Continue } `
        -StartRecorder { Start-Process -FilePath $Samply -PassThru -WindowStyle Hidden -ArgumentList $argv }
    $r.Messages
    "outcome: $($r.Outcome) (session ours: $($r.Owned), stopped by this run: $($r.Stopped))"
    if ($r.Outcome -ne 'Recorded') {
        $message = "kernel recording did not complete ($($r.Outcome)); raw trace retained at $Etl"
        $remaining = Get-RemainingKernelSessionWarning (& $getSession) -Etl $Etl
        if ($remaining) {
            Write-Warning $remaining
            $message += " $remaining"
        }
        throw $message
    }
    Get-ChildItem -LiteralPath (Split-Path -Parent $Out) | ForEach-Object { "$($_.Name) $($_.Length)" }
} finally {
    Stop-Transcript | Out-Null
}
