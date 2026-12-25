<#
.SYNOPSIS
  The ownership rule for the system-wide "NT Kernel Logger" ETW session, shared by
  profile-larp-cpu-elevated.ps1 and its regression test (tests\kernel-session.Tests.ps1).

.DESCRIPTION
  There is one "NT Kernel Logger" session for the whole system. samply records through it on
  Windows and leaves it running when it is stopped, so the elevated script has to stop it
  afterwards, but only when it can prove the session is the one this run's samply opened.

  The proof is the session's log file: samply writes the kernel trace to the -Etl path this
  run chose (a fresh folder), so a session logging to exactly that file is ours. The session
  is read through Get-EtwTraceSession, whose LocalFilePath does not depend on the Windows
  display language (the text logman prints is localized).

  Invoke-ScopedKernelRecording takes the three operations that touch the system as script
  blocks, so the test can replay the races with fakes and no real session is involved:
    GetSession   { }            -> $null, or an object with a LocalFilePath property
    StopSession  { }            -> stops the "NT Kernel Logger" session
    StartRecorder { }           -> a started process-like object (HasExited, ExitCode, Id, Kill())
#>

$script:KernelSessionName = 'NT Kernel Logger'

function Test-SameFile([string]$A, [string]$B) {
    if (-not $A -or -not $B) { return $false }
    $norm = { param($p) [IO.Path]::GetFullPath($p).TrimEnd('\').ToLowerInvariant() }
    try { return (& $norm $A) -eq (& $norm $B) } catch { return $false }
}

function Get-RemainingKernelSessionWarning {
    param($Session, [string]$Etl)

    if (-not $Session) { return }
    $path = $Session.LocalFilePath
    if (-not $path) { $path = '<path unavailable>' }
    $stop = "stop it from an elevated PowerShell with Stop-EtwTraceSession -Name '$script:KernelSessionName'."
    if ($Etl -and (Test-SameFile $path $Etl)) {
        return "The $script:KernelSessionName session is still active and writing to '$path', this capture's own trace: $stop"
    }
    "The $script:KernelSessionName session is still active and may keep writing to '$path'. " +
        "Close the tool that owns it. If you have verified that it belongs to this failed capture, $stop"
}

function Invoke-ScopedKernelRecording {
    param(
        [Parameter(Mandatory)][string]$Etl,
        [Parameter(Mandatory)][int]$DurationS,
        [Parameter(Mandatory)][scriptblock]$GetSession,
        [Parameter(Mandatory)][scriptblock]$StopSession,
        [Parameter(Mandatory)][scriptblock]$StartRecorder,
        # How long samply may take to open the session before the run is given up.
        [int]$StartTimeoutS = 15,
        [scriptblock]$Sleep = { param($s) Start-Sleep -Milliseconds ([int]($s * 1000)) }
    )
    # The outcome: Recorded (ours, stopped), NotStarted (refused or failed before owning it),
    # Incomplete (something else holds the session; it is left alone).
    $result = [ordered]@{ Outcome = 'NotStarted'; Owned = $false; Stopped = $false; Messages = @() }
    $say = { param($m) $result.Messages += $m }

    if (& $GetSession) {
        & $say "the $script:KernelSessionName session is already in use by another tool; not recording"
        return [pscustomobject]$result
    }

    # Stops the session if it logs to our file; for a start that did not work out.
    $stopOurs = {
        $s = & $GetSession
        if ($s -and (Test-SameFile $s.LocalFilePath $Etl)) {
            $result.Owned = $true
            & $StopSession | Out-Null
            if (& $GetSession) {
                & $say "the $script:KernelSessionName session is still active after the stop"
            } else {
                $result.Stopped = $true
                & $say "the recorder had just opened our session; it is stopped"
            }
        }
    }

    $rec = & $StartRecorder
    & $say "recorder pid $($rec.Id) started"

    # Wait for samply to open the session on our file, while samply is still running. A
    # session on another file, or samply exiting first, means the session is not ours.
    $reason = "the recorder did not open the $script:KernelSessionName session within $StartTimeoutS s"
    $waited = 0.0
    $startDone = $false
    try {
        while ($waited -lt $StartTimeoutS) {
            $s = & $GetSession
            if ($s) {
                # Our file in our fresh folder: ours, even if samply has exited since.
                if (Test-SameFile $s.LocalFilePath $Etl) {
                    $result.Owned = $true
                } else {
                    $reason = "the $script:KernelSessionName session logs to '$($s.LocalFilePath)', not '$Etl': another tool opened it; leaving it running"
                }
                break
            }
            if ($rec.HasExited) {
                $reason = "the recorder exited (code $($rec.ExitCode)) before it opened the $script:KernelSessionName session"
                break
            }
            & $Sleep 0.5
            $waited += 0.5
        }
        $startDone = $true
    } finally {
        # An error or Ctrl+C while samply starts: it would go on alone, and so would its session.
        if (-not $startDone) {
            & $say 'the start of the recording was interrupted'
            if (-not $rec.HasExited) { $rec.Kill() }
            & $Sleep 2
            & $stopOurs
            $result.Messages | ForEach-Object { Write-Warning $_ }
        }
    }
    if (-not $result.Owned) {
        if (-not $rec.HasExited) { $rec.Kill() }
        & $say $reason
        # samply may have opened the session between the last look and its end.
        & $stopOurs
        if ($result.Owned -or (& $GetSession)) { $result.Outcome = 'Incomplete' }
        return [pscustomobject]$result
    }

    if ($rec.HasExited) {
        & $say "the recorder exited (code $($rec.ExitCode)) right after opening the session; the trace is incomplete"
        $current = & $GetSession
        if ($current -and (Test-SameFile $current.LocalFilePath $Etl)) {
            & $StopSession
            $after = & $GetSession
            if (-not $after) {
                $result.Stopped = $true
            } elseif (Test-SameFile $after.LocalFilePath $Etl) {
                & $say "stop did not end the $script:KernelSessionName session; it is still logging to our file"
            } else {
                & $say "the $script:KernelSessionName session now logs to '$($after.LocalFilePath)': not ours; leaving it running"
            }
        } elseif ($current) {
            & $say "the $script:KernelSessionName session now logs to '$($current.LocalFilePath)': not ours; leaving it running"
        }
        $result.Outcome = 'Incomplete'
        return [pscustomobject]$result
    }
    & $say "recording for $DurationS s into $Etl"
    # From here the recorder and the session are this run's. The finally block stops both
    # however the wait ends: after the duration, on an error, or on Ctrl+C in the window.
    $waitedOut = $false
    $oursAtEnd = $false
    $tryDone = $false
    try {
        & $Sleep $DurationS
        if ($rec.HasExited) {
            & $say "the recorder exited (code $($rec.ExitCode)) before the requested duration; the trace is incomplete"
        } else {
            # Still ours at the end of the duration: if it is gone after the recorder is
            # stopped, stopping the recorder ended it and the trace covers the whole time.
            $s = & $GetSession
            $oursAtEnd = [bool]($s -and (Test-SameFile $s.LocalFilePath $Etl))
            $waitedOut = $true
        }
        $tryDone = $true
    } finally {
        if (-not $tryDone) { & $say "the recording was interrupted; the trace is incomplete" }
        # samply waits for Ctrl+C on Windows, so the one this run started is stopped here.
        if (-not $rec.HasExited) { $rec.Kill() }
        & $Sleep 2

        # Stop the session only if it still logs to our file: during the recording another tool
        # cannot open a second one, but samply may have closed ours and something else taken it.
        $s = & $GetSession
        if ($s -and (Test-SameFile $s.LocalFilePath $Etl)) {
            & $StopSession
            $after = & $GetSession
            if (-not $after) {
                $result.Stopped = $true
                $result.Outcome = if ($waitedOut) { 'Recorded' } else { 'Incomplete' }
            } elseif (Test-SameFile $after.LocalFilePath $Etl) {
                & $say "stop did not end the $script:KernelSessionName session; it is still logging to our file; leaving it running"
                $result.Outcome = 'Incomplete'
            } else {
                & $say "the $script:KernelSessionName session now logs to '$($after.LocalFilePath)': not ours; leaving it running"
                $result.Outcome = 'Incomplete'
            }
        } elseif ($s) {
            & $say "the $script:KernelSessionName session now logs to '$($s.LocalFilePath)': not ours; leaving it running"
            $result.Outcome = 'Incomplete'
        } elseif ($waitedOut -and $oursAtEnd) {
            $result.Outcome = 'Recorded'
        } else {
            & $say "our session ended before this run stopped it; the trace may be incomplete and is retained"
            $result.Outcome = 'Incomplete'
        }
        # An exception skips the return below: put the messages where the transcript keeps them.
        if (-not $tryDone) { $result.Messages | ForEach-Object { Write-Warning $_ } }
    }
    [pscustomobject]$result
}
