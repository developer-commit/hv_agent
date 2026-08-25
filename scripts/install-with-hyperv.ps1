#Requires -Version 5.1
#Requires -RunAsAdministrator

[CmdletBinding()]
param(
    [string] $AgentPath = (Join-Path $PSScriptRoot '..\target\release\hv-agent.exe'),
    [string[]] $AuthorizedPrincipal = @(),
    [switch] $Restart
)

$ErrorActionPreference = 'Stop'
$agent = (Resolve-Path -LiteralPath $AgentPath -ErrorAction Stop).Path
$restartNeeded = $false

$installWindowsFeature = Get-Command -Name Install-WindowsFeature -ErrorAction SilentlyContinue
if ($null -ne $installWindowsFeature) {
    $result = Install-WindowsFeature -Name Hyper-V -IncludeManagementTools -Restart:$false -ErrorAction Stop
    if (-not $result.Success) {
        throw 'Hyper-V installation did not complete successfully.'
    }
    $restartNeeded = [string]$result.RestartNeeded -ne 'No'
}
else {
    $result = Enable-WindowsOptionalFeature `
        -Online `
        -FeatureName Microsoft-Hyper-V `
        -All `
        -NoRestart `
        -ErrorAction Stop
    $restartNeeded = [bool]$result.RestartNeeded
}

if ($AuthorizedPrincipal.Count -gt 0) {
    $hyperVAdministratorsSid = [Security.Principal.SecurityIdentifier]::new('S-1-5-32-578')
    $hyperVAdministrators = Get-LocalGroup -SID $hyperVAdministratorsSid -ErrorAction Stop
    $memberSids = @(
        Get-LocalGroupMember -Group $hyperVAdministrators.Name -ErrorAction Stop |
            ForEach-Object { $_.SID.Value }
    )

    foreach ($principal in $AuthorizedPrincipal) {
        $account = [Security.Principal.NTAccount]::new($principal)
        $principalSid = $account.Translate([Security.Principal.SecurityIdentifier])
        if ($principalSid.Value -notin $memberSids) {
            Add-LocalGroupMember `
                -Group $hyperVAdministrators.Name `
                -Member $principal `
                -ErrorAction Stop
            $memberSids += $principalSid.Value
        }
    }
}

& $agent install-host
if ($LASTEXITCODE -ne 0) {
    throw "hv-agent host installation failed with exit code $LASTEXITCODE."
}

Write-Host 'Hyper-V and the hv-agent host components are installed.'
if ($AuthorizedPrincipal.Count -eq 0) {
    Write-Host 'No user/group was added to Hyper-V Administrators.'
}
else {
    Write-Host 'New Hyper-V Administrators membership applies after the user signs in again.'
}
if ($restartNeeded) {
    if ($Restart) {
        Restart-Computer -Force
    }
    else {
        Write-Host 'A restart is required. Re-run with -Restart or restart Windows manually.'
    }
}
