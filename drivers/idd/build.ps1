# Builds agent-hardware's IddCx driver into drivers\idd\out\. Needs no elevation; installing
# it does (install.ps1).
#
# An IddCx driver is an ordinary user-mode DLL that WUDFHost loads, so this compiles it with
# cl.exe against the WDK's stubs rather than through an MSBuild driver project. Needs Visual
# Studio's C++ tools and the WDK matching -SdkVersion (IddCx 1.2 headers and libs).
#
#   .\build.ps1            build
#   .\build.ps1 -Clean     rebuild from nothing

param(
  [string]$SdkVersion = '10.0.22000.0',
  [string]$WdfVersion = '2.33',
  [string]$IddCxVersion = '1.2',
  [switch]$Clean
)

$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$out = Join-Path $here 'out'
if ($Clean -and (Test-Path $out)) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force -Path $out | Out-Null

$kit = 'C:\Program Files (x86)\Windows Kits\10'
foreach ($need in @(
    "$kit\Include\$SdkVersion\um\iddcx\$IddCxVersion\IddCx.h",
    "$kit\Include\wdf\umdf\$WdfVersion\wdf.h",
    "$kit\Lib\wdf\umdf\x64\$WdfVersion\WdfDriverStubUm.lib",
    "$kit\Lib\$SdkVersion\um\x64\iddcx\$IddCxVersion\IddCxStub.lib")) {
  if (-not (Test-Path $need)) { throw "missing $need -- install the WDK for $SdkVersion" }
}

# vcvarsall is the reliable way to the MSVC and UCRT paths. The SDK version is pinned because
# the newest SDK installed may have no WDK beside it.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { throw 'no Visual Studio with the C++ tools found' }
$vcvars = Join-Path $vs 'VC\Auxiliary\Build\vcvarsall.bat'
& cmd /c "`"$vcvars`" x64 $SdkVersion >nul 2>&1 && set" | ForEach-Object {
  if ($_ -match '^([^=]+)=(.*)$') { Set-Item -Path "env:$($matches[1])" -Value $matches[2] }
}
if (-not $env:INCLUDE) { throw "vcvarsall could not set up x64 for SDK $SdkVersion" }

$env:INCLUDE = "$kit\Include\wdf\umdf\$WdfVersion;$kit\Include\$SdkVersion\um\iddcx\$IddCxVersion;$env:INCLUDE"
$env:LIB = "$kit\Lib\wdf\umdf\x64\$WdfVersion;$kit\Lib\$SdkVersion\um\x64\iddcx\$IddCxVersion;$env:LIB"

$names = @('driver', 'frames', 'trace')
$sources = $names | ForEach-Object { Join-Path $here "src\$_.cpp" }
$objects = $names | ForEach-Object { "$_.obj" }
$defines = @(
  '/DUMDF_VERSION_MAJOR=2',
  "/DUMDF_VERSION_MINOR=$($WdfVersion.Split('.')[1])",
  '/D_WIN32_WINNT=0x0A00',
  '/DWIN32_LEAN_AND_MEAN',
  '/DNOMINMAX'
)

Push-Location $out
try {
  # /GS and /guard:cf because this runs inside a host process shared with other drivers;
  # /W4 /WX because a warning in a driver is a bug report written in advance.
  & cl.exe /nologo /c /EHsc /W4 /WX /external:anglebrackets /external:W0 /O2 /MD /GS /guard:cf /permissive- /std:c++17 @defines $sources
  if ($LASTEXITCODE -ne 0) { throw "compile failed ($LASTEXITCODE)" }

  & link.exe /nologo /DLL /OUT:agent-hardware-idd.dll /DEBUG /OPT:REF /OPT:ICF /guard:cf @objects `
      WdfDriverStubUm.lib IddCxStub.lib d3d11.lib dxgi.lib kernel32.lib advapi32.lib ole32.lib ntdll.lib
  if ($LASTEXITCODE -ne 0) { throw "link failed ($LASTEXITCODE)" }
} finally {
  Pop-Location
}

# A fresh DriverVer per build, or pnputil sees the same package version and keeps the binary
# already in the store, which looks exactly like a change that did not take.
$stamped = Get-Date
$version = "1.0.$($stamped.ToString('MMdd')).$($stamped.ToString('HHmm'))"
(Get-Content (Join-Path $here 'agent-hardware-idd.inf')) -replace '^DriverVer\s*=.*$',
  "DriverVer   = $($stamped.ToString('MM/dd/yyyy')),$version" |
  Set-Content (Join-Path $out 'agent-hardware-idd.inf') -Encoding ascii
Write-Host "built $out\agent-hardware-idd.dll, package version $version"
Write-Host 'not signed and not installed: run install.ps1 from an elevated PowerShell'
