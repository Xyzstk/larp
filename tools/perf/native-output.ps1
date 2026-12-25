# Windows PowerShell 5.1 represents redirected native stderr as ErrorRecords.
# Capture those records without stopping the caller before it can check the exit code.
function Invoke-NativeOutput {
    param([string]$File, [object[]]$Arguments)

    $ErrorActionPreference = 'Continue'
    $PSNativeCommandUseErrorActionPreference = $false
    $global:LASTEXITCODE = $null
    $output = @(& $File @Arguments 2>&1)
    if ($null -eq $global:LASTEXITCODE) { throw "could not run $File" }
    [pscustomobject]@{ ExitCode = $global:LASTEXITCODE; Output = $output }
}
