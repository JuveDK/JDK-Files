<#
.SYNOPSIS
    Atomic zero-gap deploy of compiled rustyfiles binaries from Cargo target\fast
    into the stable production folder %LOCALAPPDATA%\rustyfiles\bin\.
#>
param(
    [string]$SourceDir = 'D:\RustBuildCache\target\fast',
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'rustyfiles\bin')
)

$ErrorActionPreference = 'Stop'
$bins = @('rustyfiles.exe', 'rustyfiles-elevated.exe', 'rustyfiles-shellguard.exe', 'directlook.exe')

$mainSrc = Join-Path $SourceDir 'rustyfiles.exe'
if (-not (Test-Path $mainSrc)) {
    throw "No se encontro $mainSrc. Compila primero con cargo build --profile fast."
}
if ((Get-Item $mainSrc).Length -lt 10MB) {
    throw "El binario $mainSrc parece incompleto (<10 MB). Deploy abortado."
}

New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null

# Stage .new files while live rustyfiles keeps running uninterrupted
$staged = @()
foreach ($b in $bins) {
    $src = Join-Path $SourceDir $b
    if (Test-Path $src) {
        $dstNew = Join-Path $InstallDir "$b.new"
        Copy-Item $src $dstNew -Force
        $staged += $b
    }
}

# Brief swap (<1s) only after all files are staged and verified
Get-Process rustyfiles, rustyfiles-shellguard -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 600

foreach ($b in $staged) {
    $dst = Join-Path $InstallDir $b
    $dstNew = Join-Path $InstallDir "$b.new"
    $dstOld = Join-Path $InstallDir "$b.old"
    if (Test-Path $dstOld) { Remove-Item $dstOld -Force -ErrorAction SilentlyContinue }
    if (Test-Path $dst) { Move-Item $dst $dstOld -Force -ErrorAction SilentlyContinue }
    Move-Item $dstNew $dst -Force
    if (Test-Path $dstOld) { Remove-Item $dstOld -Force -ErrorAction SilentlyContinue }
}

$liveExe = Join-Path $InstallDir 'rustyfiles.exe'
$res = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{
    CommandLine = "`"$liveExe`""
    CurrentDirectory = $InstallDir
}
if ($res.ReturnValue -ne 0) {
    throw "Error al iniciar $liveExe (ReturnValue=$($res.ReturnValue))"
}
Start-Sleep -Seconds 2
Get-Process *rusty* -ErrorAction SilentlyContinue | Format-Table Id, ProcessName, StartTime, Path -AutoSize
