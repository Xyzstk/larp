$ErrorActionPreference = 'Stop'
. (Join-Path (Split-Path $PSScriptRoot) 'native-output.ps1')

$cmd = (Get-Command cmd.exe -CommandType Application).Source
$ok = Invoke-NativeOutput $cmd @('/d', '/c', 'echo progress 1>&2 & echo data & exit /b 0')
if ($ok.ExitCode -ne 0 -or ($ok.Output -join ' ') -notmatch 'progress' -or
    ($ok.Output | Where-Object { $_ -is [string] } | ForEach-Object { $_.Trim() }) -notcontains 'data') {
    throw 'Successful native command lost output or returned the wrong exit code'
}
$failure = Invoke-NativeOutput $cmd @('/d', '/c', 'echo failed 1>&2 & exit /b 7')
if ($failure.ExitCode -ne 7 -or ($failure.Output -join ' ') -notmatch 'failed') {
    throw 'Failed native command lost stderr or returned the wrong exit code'
}
if ($ErrorActionPreference -ne 'Stop') { throw 'Caller error preference changed' }
'Two native output tests passed'
