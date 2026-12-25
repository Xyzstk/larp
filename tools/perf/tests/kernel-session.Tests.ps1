<#
.SYNOPSIS
  Regression test for kernel-session.ps1: replays the races around the system-wide
  "NT Kernel Logger" session with fakes. No real ETW session is queried, started or stopped,
  and no elevation is needed.

  powershell -NoProfile -ExecutionPolicy Bypass -File tools\perf\tests\kernel-session.Tests.ps1
#>
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\kernel-session.ps1')

$ours = 'C:\profiles\run1\larp-cpu.kernel.etl'
$theirs = 'C:\Windows\Temp\other-tool.etl'
$failures = 0

# One fake world per case. $Sessions lists what successive GetSession calls see: $null (no
# session) or the file the session logs to; the last entry repeats. $ExitAt: the GetSession
# call at which the fake recorder has exited (0: already exited when it is first checked).
# StopClearsSession controls whether the fake StopSession call actually removes the session.
function New-World([object[]]$Sessions, [int]$ExitAt = -1, [int]$ExitCode = 0, [bool]$StopClearsSession = $true) {
    $w = [pscustomobject]@{ Calls = 0; Stops = 0; Started = 0; Killed = 0; Sessions = $Sessions; ExitAt = $ExitAt; StopRequested = $false; StopClearsSession = $StopClearsSession; Rec = $null }
    $rec = [pscustomobject]@{ Id = 4242; ExitCode = $ExitCode; Exited = $false; World = $w }
    $rec | Add-Member ScriptProperty HasExited { $this.Exited -or ($this.World.ExitAt -ge 0 -and $this.World.Calls -gt $this.World.ExitAt) }
    $rec | Add-Member ScriptMethod Kill { $this.Exited = $true; $this.World.Killed++ }
    $w.Rec = $rec
    $w
}
# $Wait: the fake wait; it gets the world too, so a case can end the recorder or throw during it.
function Invoke-Case([string]$Name, $World, [scriptblock]$Check, [scriptblock]$Wait = { param($s, $w) }) {
    $w = $World
    $fakeWait = $Wait
    $w | Add-Member NoteProperty Thrown $null
    $r = $null
    try {
    $r = Invoke-ScopedKernelRecording -Etl $ours -DurationS 60 -StartTimeoutS 2 -Sleep { param($s) & $fakeWait $s $w } `
        -GetSession {
            if ($w.StopRequested -and $w.StopClearsSession) {
                $w.Calls++
                return
            }
            $i = [math]::Min($w.Calls, $w.Sessions.Count - 1); $w.Calls++
            $f = $w.Sessions[$i]
            if ($f) { [pscustomobject]@{ LocalFilePath = $f } }
        } `
        -StopSession { $w.Stops++; $w.StopRequested = $true } `
        -StartRecorder { $w.Started++; $w.Rec } 3>$null
    } catch { $w.Thrown = $_.Exception.Message }
    try {
        & $Check $r $w
        "ok    $Name"
    } catch {
        "FAIL  $Name : $($_.Exception.Message)"
        "      outcome=$($r.Outcome) owned=$($r.Owned) stopped=$($r.Stopped) stops=$($w.Stops) killed=$($w.Killed)"
        $r.Messages | ForEach-Object { "      | $_" }
        $script:failures++
    }
}
function Assert($cond, [string]$what) { if (-not $cond) { throw $what } }

Invoke-Case 'a session already running: nothing is started or stopped' (New-World @($theirs)) {
    param($r, $w)
    Assert ($r.Outcome -eq 'NotStarted') 'outcome NotStarted'
    Assert ($w.Started -eq 0) 'recorder not started'
    Assert ($w.Stops -eq 0) 'no stop'
}

# The reviewers' case: free at first, the recorder fails at once, another tool takes the session.
Invoke-Case 'failed start, then another tool opens the session: it is left running' (New-World @($null, $theirs) -ExitAt 0 -ExitCode 1) {
    param($r, $w)
    Assert ($w.Stops -eq 0) 'no stop of a session that is not ours'
    Assert ($r.Outcome -eq 'Incomplete') 'outcome Incomplete'
    Assert (-not $r.Owned) 'not owned'
}

Invoke-Case 'the recorder exits before any session exists: nothing to stop' (New-World @($null) -ExitAt 0 -ExitCode 1) {
    param($r, $w)
    Assert ($w.Stops -eq 0) 'no stop'
    Assert ($r.Outcome -eq 'NotStarted') 'outcome NotStarted'
    Assert ($r.Messages -match 'exited \(code 1\) before') 'reports the early exit'
}

Invoke-Case 'another tool wins the race while the recorder starts: recorder stopped, session left' (New-World @($null, $null, $theirs)) {
    param($r, $w)
    Assert ($w.Stops -eq 0) 'no stop'
    Assert ($w.Killed -eq 1) 'our recorder is stopped'
    Assert ($r.Outcome -eq 'Incomplete') 'outcome Incomplete'
}

Invoke-Case 'normal run: our session is stopped once' (New-World @($null, $ours)) {
    param($r, $w)
    Assert ($r.Owned) 'owned'
    Assert ($w.Stops -eq 1) 'stopped once'
    Assert ($w.Killed -eq 1) 'recorder stopped after the duration'
    Assert ($r.Outcome -eq 'Recorded') 'outcome Recorded'
}

Invoke-Case 'stop failure leaves our session running and reports incomplete' (New-World @($null, $ours) -StopClearsSession $false) {
    param($r, $w)
    Assert ($w.Stops -eq 1) 'stop attempted once'
    Assert (-not $r.Stopped) 'stop is not reported as successful'
    Assert ($r.Outcome -eq 'Incomplete') 'outcome Incomplete'
    Assert ($r.Messages -match 'still logging to our file') 'reports the still-running owned session'
}

Invoke-Case 'recorder exits after another tool takes the session: do not stop it' (New-World @($null, $ours, $theirs) -ExitAt 1) {
    param($r, $w)
    Assert ($w.Stops -eq 0) 'another tool session is not stopped'
    Assert (-not $r.Stopped) 'stop is not reported'
    Assert ($r.Outcome -eq 'Incomplete') 'outcome Incomplete'
}

Invoke-Case 'our session replaced by another before cleanup: left running' (New-World @($null, $ours, $theirs)) {
    param($r, $w)
    Assert ($w.Stops -eq 0) 'no stop'
    Assert ($r.Outcome -eq 'Incomplete') 'outcome Incomplete'
}

Invoke-Case 'our session gone before the duration ends: nothing to stop, trace incomplete' (New-World @($null, $ours, $null)) {
    param($r, $w)
    Assert ($w.Stops -eq 0) 'no stop'
    Assert ($r.Outcome -eq 'Incomplete') 'outcome Incomplete: something else ended the trace'
    Assert ($r.Messages -match 'ended before this run stopped it') 'reports the lost session'
}

Invoke-Case 'stopping the recorder ends our session itself: recorded' (New-World @($null, $ours, $ours, $null)) {
    param($r, $w)
    Assert ($w.Stops -eq 0) 'no stop needed'
    Assert ($w.Killed -eq 1) 'recorder stopped after the duration'
    Assert ($r.Outcome -eq 'Recorded') 'outcome Recorded'
}

Invoke-Case 'the recorder exits with code 3 during the duration: our session stopped, trace incomplete' (New-World @($null, $ours) -ExitCode 3) {
    param($r, $w)
    Assert ($w.Killed -eq 0) 'nothing left to kill'
    Assert ($w.Stops -eq 1) 'our session is stopped'
    Assert ($r.Stopped) 'stop reported'
    Assert ($r.Outcome -eq 'Incomplete') 'outcome Incomplete, so the ETL is not imported and deleted'
    Assert ($r.Messages -match 'exited \(code 3\) before the requested duration') 'reports the early exit'
} -Wait { param($s, $w) if ($s -eq 60) { $w.Rec.Exited = $true } }

# The reviewer's case: nothing is left to stop, and nobody may take that for a full recording.
Invoke-Case 'the recorder exits during the duration and its session is gone: trace incomplete' (New-World @($null, $ours, $null) -ExitCode 7) {
    param($r, $w)
    Assert ($w.Stops -eq 0) 'nothing to stop'
    Assert (-not $r.Stopped) 'no stop reported'
    Assert ($r.Outcome -eq 'Incomplete') 'outcome Incomplete, so the ETL is not imported and deleted'
    Assert ($r.Messages -match 'exited \(code 7\) before the requested duration') 'reports the early exit'
} -Wait { param($s, $w) if ($s -eq 60) { $w.Rec.Exited = $true } }

Invoke-Case 'the wait is interrupted: recorder killed and our session stopped once, then the error goes on' (New-World @($null, $ours)) {
    param($r, $w)
    Assert ($w.Thrown -eq 'interrupted') 'the interruption reaches the caller'
    Assert ($w.Killed -eq 1) 'recorder killed'
    Assert ($w.Stops -eq 1) 'our session stopped once'
} -Wait { param($s, $w) if ($s -eq 60) { throw 'interrupted' } }

Invoke-Case 'the recorder dies right after opening our session: ours is stopped at once' (New-World @($null, $ours) -ExitAt 1 -ExitCode 3) {
    param($r, $w)
    Assert ($r.Owned) 'owned (our file)'
    Assert ($w.Stops -eq 1) 'stopped so the trace stops growing'
    Assert ($r.Outcome -eq 'Incomplete') 'outcome Incomplete'
}

Invoke-Case 'no session within the timeout: recorder stopped, nothing else' (New-World @($null)) {
    param($r, $w)
    Assert ($w.Stops -eq 0) 'no stop'
    Assert ($w.Killed -eq 1) 'recorder stopped'
    Assert ($r.Outcome -eq 'NotStarted') 'outcome NotStarted'
}

Invoke-Case 'our session opens just after the timeout: it is stopped too' (New-World @($null, $null, $null, $null, $null, $ours)) {
    param($r, $w)
    Assert ($w.Killed -eq 1) 'recorder stopped'
    Assert ($w.Stops -eq 1) 'our session stopped once'
    Assert ($r.Stopped) 'stop reported'
    Assert ($r.Outcome -eq 'Incomplete') 'outcome Incomplete'
}

Invoke-Case 'the start is interrupted as our session opens: recorder killed and session stopped' (New-World @($null, $null, $ours)) {
    param($r, $w)
    Assert ($w.Thrown -eq 'interrupted') 'the interruption reaches the caller'
    Assert ($w.Killed -eq 1) 'recorder killed'
    Assert ($w.Stops -eq 1) 'our session stopped once'
} -Wait { param($s, $w) if ($s -eq 0.5) { throw 'interrupted' } }

Invoke-Case 'the start is interrupted while another tool holds the session: that is left running' (New-World @($null, $null, $theirs)) {
    param($r, $w)
    Assert ($w.Thrown -eq 'interrupted') 'the interruption reaches the caller'
    Assert ($w.Killed -eq 1) 'recorder killed'
    Assert ($w.Stops -eq 0) 'no stop'
} -Wait { param($s, $w) if ($s -eq 0.5) { throw 'interrupted' } }

Invoke-Case 'the file match ignores case' (New-World @($null, $ours.ToUpperInvariant())) {
    param($r, $w)
    Assert ($r.Owned) 'owned'
    Assert ($w.Stops -eq 1) 'stopped once'
}

$remaining = Get-RemainingKernelSessionWarning ([pscustomobject]@{ LocalFilePath = $ours })
Assert ($remaining.Contains($ours)) 'warning includes the live file'
Assert ($remaining.Contains('If you have verified')) 'a session of unknown origin needs checking first'
$own = Get-RemainingKernelSessionWarning ([pscustomobject]@{ LocalFilePath = $ours }) -Etl $ours
Assert ($own.Contains("this capture's own trace") -and $own.Contains("Stop-EtwTraceSession -Name 'NT Kernel Logger'")) 'a session on our own file is called ours'
Assert ($remaining.Contains("Stop-EtwTraceSession -Name 'NT Kernel Logger'")) 'warning names the recovery command'
Assert (-not (Get-RemainingKernelSessionWarning $null)) 'no warning when the session is gone'
$unknown = Get-RemainingKernelSessionWarning ([pscustomobject]@{ LocalFilePath = $null })
Assert ($unknown.Contains('<path unavailable>')) 'warning is still emitted when the live file is unknown'

if ($failures) { "$failures case(s) failed"; exit 1 }
'all cases passed'
