<#
.SYNOPSIS
    Atomic zero-gap deploy of compiled rustyfiles binaries from Cargo target\fast
    into the stable production folder %LOCALAPPDATA%\rustyfiles\bin\.
#>
param(
    [string]$Profile = 'fast',
    [string]$SourceDir = '',
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'rustyfiles\bin')
)

if ([string]::IsNullOrWhiteSpace($SourceDir)) {
    $SourceDir = Join-Path 'D:\RustBuildCache\target' $Profile
}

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

# Brief swap (<1s) only after all files are staged and verified.
# First ask the running dock and main windows to shut down cleanly so TrayHost flushes its session cache and restores Explorer's taskbar cleanly.
try {
    $sid = (Get-Process -Id $PID).SessionId
    $sessSuffix = if ($sid -gt 1) { "-s$sid" } else { "" }
    $pipeName = "rustyfiles-dock-$($env:USERNAME)$sessSuffix"
    $pipe = New-Object System.IO.Pipes.NamedPipeClientStream('.', $pipeName, [System.IO.Pipes.PipeDirection]::Out)
    $pipe.Connect(400)
    $bytes = [System.Text.Encoding]::UTF8.GetBytes("stop`n")
    $pipe.Write($bytes, 0, $bytes.Length)
    $pipe.Flush()
    $pipe.Dispose()
} catch {
    # Dock pipe absent or already closing; proceed with window close / fallback.
}
Get-Process rustyfiles -ErrorAction SilentlyContinue | ForEach-Object { try { [void]$_.CloseMainWindow() } catch {} }
$deadline = (Get-Date).AddMilliseconds(2500)
while ((Get-Date) -lt $deadline) {
    if (-not (Get-Process rustyfiles, rustyfiles-shellguard -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 100
}
Get-Process rustyfiles, rustyfiles-shellguard -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 300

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
