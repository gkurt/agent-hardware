<#
.SYNOPSIS
    Register agent-hardware's Media Foundation camera source for the whole machine (once).

.DESCRIPTION
    `agent-hardware plug camera --via mf` makes a Windows 11 virtual camera whose frames come
    from agent_hardware_mfcam.dll, which the Frame Server service (LocalService, session 0)
    loads by CLSID. That service sees only HKLM's COM classes and cannot read a DLL inside a
    user's profile, so this script, run elevated:

      1. copies the DLL to %ProgramFiles%\agent-hardware\mfcam, named after its SHA-256 so a
         copy the Frame Server still has loaded never blocks an upgrade;
      2. runs `regsvr32` on the copy, whose DllRegisterServer writes the slot CLSIDs under
         HKLM\Software\Classes\CLSID and makes %ProgramData%\agent-hardware\mfcam, where
         daemons put their cameras' frame files;
      3. deletes older copies nothing is registered to.

    -Unregister removes the CLSIDs (regsvr32 /u) and the copies it can delete.

.PARAMETER Dll
    The DLL to install. Defaults to the first of: beside agent-hardware.exe on PATH, then
    target\release and target\debug of this repository.

.EXAMPLE
    # From an elevated PowerShell, after `cargo build -p agent-hardware-mfcam --release`:
    powershell -ExecutionPolicy Bypass -File crates\agent-hardware-mfcam\register.ps1
#>
param(
    [string]$Dll,
    [switch]$Unregister
)

$ErrorActionPreference = 'Stop'

$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run this from an elevated PowerShell: the camera source is registered under HKLM.'
}

$installDir = Join-Path $env:ProgramFiles 'agent-hardware\mfcam'
$name = 'agent_hardware_mfcam'

function Invoke-Regsvr32([string[]]$Arguments) {
    $process = Start-Process -FilePath "$env:SystemRoot\System32\regsvr32.exe" -ArgumentList $Arguments -Wait -PassThru
    if ($process.ExitCode -ne 0) {
        throw "regsvr32 $($Arguments -join ' ') failed with exit code $($process.ExitCode)"
    }
}

function Remove-StaleCopies([string]$Keep) {
    if (-not (Test-Path $installDir)) { return }
    Get-ChildItem $installDir -Filter "$name-*.dll" | Where-Object { $_.FullName -ne $Keep } | ForEach-Object {
        # A copy the Frame Server still has loaded cannot be deleted; the next run retries.
        try { Remove-Item $_.FullName -Force } catch { Write-Host "kept $($_.FullName) (in use)" }
    }
}

if ($Unregister) {
    $copy = Get-ChildItem $installDir -Filter "$name-*.dll" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($copy) {
        Invoke-Regsvr32 @('/s', '/u', "`"$($copy.FullName)`"")
    }
    Remove-StaleCopies -Keep ''
    Write-Host 'Unregistered the agent-hardware camera source.'
    return
}

if (-not $Dll) {
    $candidates = @()
    $exe = Get-Command agent-hardware.exe -ErrorAction SilentlyContinue
    if ($exe) { $candidates += Join-Path (Split-Path $exe.Source) "$name.dll" }
    $repo = Resolve-Path (Join-Path $PSScriptRoot '..\..')
    $candidates += Join-Path $repo "target\release\$name.dll"
    $candidates += Join-Path $repo "target\debug\$name.dll"
    $Dll = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $Dll) {
        throw "No $name.dll found (looked in: $($candidates -join ', ')). Build it with ``cargo build -p agent-hardware-mfcam --release`` or pass -Dll."
    }
}
$Dll = (Resolve-Path $Dll).Path

$hash = (Get-FileHash -Algorithm SHA256 $Dll).Hash.Substring(0, 16).ToLowerInvariant()
New-Item -ItemType Directory -Force $installDir | Out-Null
$copy = Join-Path $installDir "$name-$hash.dll"
if (-not (Test-Path $copy)) {
    Copy-Item $Dll $copy
}

Invoke-Regsvr32 @('/s', "`"$copy`"")
Remove-StaleCopies -Keep $copy
Write-Host "Registered $copy for agent-hardware's Media Foundation cameras."
