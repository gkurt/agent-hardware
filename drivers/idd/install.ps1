# Test-signs the built driver and installs it into the driver store. Elevated PowerShell only.
#
#   .\install.ps1            sign and install (run build.ps1 first)
#   .\install.ps1 -Out dir   ...the build in dir instead of out\ (agent-hardware setup runs
#                            this script from its own copy, so it says where the build is)
#   .\install.ps1 -Remove    remove any agent-hardware display devices, the package and the
#                            test certificate
#
# A test-signed driver loads only with test signing on, which needs Secure Boot off:
#
#   bcdedit /set testsigning on        (elevated; then reboot)
#
# Both are machine-wide, this script changes neither, and -Remove does not turn them back.
# The test certificate goes into the machine's Root and TrustedPublisher stores: a dev
# machine's trust decision, which -Remove takes back. A release needs the driver attested
# through Microsoft's Partner Center instead, and then none of this.
#
# Getting out if a display goes wrong: unplug it (`agent-hardware unplug <id>`) or stop the
# daemon (`agent-hardware stop`, or kill it), since no device outlives the daemon; Win+P "PC
# screen only" brings windows back from a display you cannot see; Win+Ctrl+Shift+B restarts the
# graphics stack. A driver fault takes down WUDFHost.exe, which Windows restarts; it cannot
# bugcheck the machine.

param([switch]$Remove, [string]$Out)

$ErrorActionPreference = 'Stop'
$out = if ($Out) { $Out } else { Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Path) 'out' }
$subject = 'CN=agent-hardware Indirect Display (test)'
$inf = 'agent-hardware-idd.inf'

$elevated = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
  [Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $elevated) { throw 'run this from an elevated PowerShell' }

# A software device keeps the driver it first bound to and lingers as a phantom after the
# daemon that made it exits, so a newer package would install and never load. Removing the
# devices makes the next plug bind afresh.
function Remove-Displays {
  foreach ($device in @(Get-PnpDevice -InstanceId 'SWD\AgentHardwareIdd\*' -ErrorAction SilentlyContinue)) {
    Write-Host "removing device $($device.InstanceId)"
    pnputil /remove-device $device.InstanceId | Out-Null
  }
}

# The store renames a package oemNN.inf; this finds ours by its original name.
function Get-Published {
  $published = $null
  foreach ($line in (pnputil /enum-drivers)) {
    if ($line -match '^\s*Published Name:\s*(\S+)') { $published = $matches[1]; continue }
    if ($line -match "^\s*Original Name:\s*$([regex]::Escape($inf))\s*$" -and $published) { $published }
  }
}

if ($Remove) {
  Remove-Displays
  $packages = @(Get-Published)
  if ($packages.Count -eq 0) { Write-Host 'no agent-hardware display driver installed' }
  foreach ($name in $packages) {
    Write-Host "removing $name"
    pnputil /delete-driver $name | Write-Host
  }
  Get-ChildItem Cert:\LocalMachine\Root, Cert:\LocalMachine\TrustedPublisher, Cert:\CurrentUser\My |
    Where-Object Subject -eq $subject | Remove-Item
  Write-Host 'removed. Test signing is as it was; turn it off yourself if you are done (bcdedit /set testsigning off).'
  return
}

if (-not (Test-Path (Join-Path $out 'agent-hardware-idd.dll'))) { throw 'nothing built: run build.ps1 first' }

# A driver that installs and then silently refuses to load is the confusing failure, so say it
# first. SystemStartOptions is what the boot loader actually applied.
$options = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control').SystemStartOptions
if ($options -notmatch 'TESTSIGNING') {
  Write-Warning 'test signing is off: the driver will install and Windows will refuse to load it.'
  Write-Warning 'To turn it on (Secure Boot must be off): bcdedit /set testsigning on, then reboot.'
}

$cert = Get-ChildItem Cert:\CurrentUser\My | Where-Object Subject -eq $subject | Select-Object -First 1
if (-not $cert) {
  Write-Host 'making a test certificate'
  # Code signing EKU, not a CA.
  $cert = New-SelfSignedCertificate -Type Custom -Subject $subject -KeyUsage DigitalSignature `
    -CertStoreLocation Cert:\CurrentUser\My -NotAfter (Get-Date).AddYears(2) `
    -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
}
# Root so the signature chains, TrustedPublisher so pnputil does not prompt.
$temporary = Join-Path $env:TEMP 'agent-hardware-idd-test.cer'
Export-Certificate -Cert $cert -FilePath $temporary | Out-Null
foreach ($store in @('Root', 'TrustedPublisher')) {
  if (-not (Get-ChildItem "Cert:\LocalMachine\$store" | Where-Object Thumbprint -eq $cert.Thumbprint)) {
    Import-Certificate -FilePath $temporary -CertStoreLocation "Cert:\LocalMachine\$store" | Out-Null
  }
}
Remove-Item $temporary

$kit = 'C:\Program Files (x86)\Windows Kits\10\bin'
$inf2cat = (Get-ChildItem $kit -Recurse -Filter Inf2Cat.exe | Select-Object -First 1).FullName
$signtool = (Get-ChildItem $kit -Recurse -Filter signtool.exe | Where-Object FullName -like '*\x64\*' | Select-Object -First 1).FullName
if (-not $inf2cat -or -not $signtool) { throw 'Inf2Cat or signtool not found in the WDK' }

# The catalog covers only the INF and the DLL; the build's objects stay out of the package.
$package = Join-Path $out 'package'
if (Test-Path $package) { Remove-Item -Recurse -Force $package }
New-Item -ItemType Directory -Path $package | Out-Null
Copy-Item (Join-Path $out 'agent-hardware-idd.dll'), (Join-Path $out $inf) $package

& $signtool sign /fd sha256 /sha1 $cert.Thumbprint /s My (Join-Path $package 'agent-hardware-idd.dll')
if ($LASTEXITCODE -ne 0) { throw "signing the DLL failed ($LASTEXITCODE)" }
& $inf2cat /driver:$package /os:10_X64 /uselocaltime
if ($LASTEXITCODE -ne 0) { throw "Inf2Cat failed ($LASTEXITCODE)" }
& $signtool sign /fd sha256 /sha1 $cert.Thumbprint /s My (Join-Path $package 'agent-hardware-idd.cat')
if ($LASTEXITCODE -ne 0) { throw "signing the catalog failed ($LASTEXITCODE)" }

Remove-Displays
$added = & pnputil /add-driver (Join-Path $package $inf) /install
if ($LASTEXITCODE -ne 0) { throw "pnputil failed ($LASTEXITCODE): $added" }
$added | Write-Host

# Only one package of ours should match, or ranking picks and it is not always the newest.
# Nothing is bound to the older ones now, so no /uninstall (which can leave a reboot pending).
$keep = ($added | Select-String 'Published Name:\s*(\S+)').Matches.Groups[1].Value
foreach ($name in @(Get-Published)) {
  if ($name -ne $keep) {
    Write-Host "dropping superseded $name"
    pnputil /delete-driver $name | Out-Null
  }
}
Write-Host "installed as $keep. Nothing appears until agent-hardware plugs a display (--via idd)."
