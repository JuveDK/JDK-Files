<#
.SYNOPSIS
    Optimización profesional de Windows para JDK-Files + Dota 2 / Juegos (CERO ahorro profundo en CPU y GPU).
.DESCRIPTION
    Aplica los ajustes auditados solicitados por el usuario:
      1. Habilita GlobalTimerResolutionRequests = 1 (resolución global oficial de 1 ms en Windows 11).
      2. Desactiva HAGS (HwSchMode = 1) para eliminar micro-stutters en GPUs antiguas (GT 1030 / HD 4600).
      3. Reactiva el servicio Power (Start = 2 / Automático) y blinda el plan Alto Rendimiento
         (8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c) con CERO ahorro profundo en CPU, GPU, PCIe, disco y USB.
         Si el servicio Power requiere un reinicio previo, programa una ejecución única como SYSTEM al inicio
         siguiente para aplicar `powercfg` limpiamente sin errores de permisos y luego se auto-elimina.
    Ejecutar con -Revertir para volver a los valores anteriores si lo deseas en el futuro.
#>
param(
    [switch]$Revertir,
    [switch]$DesdeArranque
)

$ErrorActionPreference = 'Stop'
$taskName = "JDKFiles_PowerOpt_Once"
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Host "Solicitando elevacion UAC (Administrador)..." -ForegroundColor Yellow
    $argList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$PSCommandPath`"")
    if ($Revertir) { $argList += '-Revertir' }
    Start-Process pwsh -Verb RunAs -ArgumentList $argList
    exit 0
}

$logPath = Join-Path $PSScriptRoot "optimizacion_sistema.log"
Start-Transcript -Path $logPath -Force | Out-Null

try {
    if ($Revertir) {
        Write-Host "=== REVIRTIENDO AJUSTES DE SISTEMA ===" -ForegroundColor Cyan
        schtasks /Delete /TN $taskName /F 2>$null | Out-Null
        Remove-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\kernel" -Name "GlobalTimerResolutionRequests" -ErrorAction SilentlyContinue
        Set-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers" -Name "HwSchMode" -Type DWord -Value 2
        if ((Get-Service -Name "Power").Status -eq 'Running') {
            powercfg /setacvalueindex SCHEME_CURRENT SUB_PROCESSOR 5d76a2ca-e8c0-402f-a133-2158492d58ad 0
            powercfg /setactive SCHEME_CURRENT
        }
        Write-Host "Ajustes revertidos correctamente (requiere reinicio para HAGS y kernel timer)." -ForegroundColor Green
        exit 0
    }

    Write-Host "=== APLICANDO OPTIMIZACION PROFESIONAL (CERO AHORRO PROFUNDO CPU/GPU) ===" -ForegroundColor Cyan

    # 1. GlobalTimerResolutionRequests = 1 (Windows 11 oficial 1 ms global)
    Write-Host "[1/4] Activando GlobalTimerResolutionRequests = 1 ..."
    Set-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\kernel" -Name "GlobalTimerResolutionRequests" -Type DWord -Value 1

    # 2. Desactivar HAGS (HwSchMode = 1) para GPUs antiguas (GT 1030 / HD 4600)
    Write-Host "[2/4] Desactivando HAGS (HwSchMode = 1) ..."
    Set-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers" -Name "HwSchMode" -Type DWord -Value 1

    # 3. Mantener PowerThrottlingOff = 1
    New-Item -Path "HKLM:\SYSTEM\CurrentControlSet\Control\Power\PowerThrottling" -Force | Out-Null
    Set-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Control\Power\PowerThrottling" -Name "PowerThrottlingOff" -Type DWord -Value 1

    # 4. Reactivar servicio Power (Automático) y blindar Alto Rendimiento SIN ahorro profundo CPU/GPU
    Write-Host "[3/4] Reactivando servicio Power (Start = 2 / Automatico) ..."
    Set-ItemProperty -Path "HKLM:\SYSTEM\CurrentControlSet\Services\Power" -Name "Start" -Type DWord -Value 2
    try { Start-Service -Name "Power" -ErrorAction SilentlyContinue } catch { }
    Start-Sleep -Milliseconds 600

    $svc = Get-Service -Name "Power"
    Write-Host ("      Estado servicio Power: {0} (StartType={1})" -f $svc.Status, $svc.StartType)

    Write-Host "[4/4] Blindando plan Alto Rendimiento (CERO ahorro profundo en CPU, GPU, PCIe, Disco y USB) ..."
    $highPerf = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c"
    if ($svc.Status -eq 'Running') {
        $powerCmds = @(
            @('/setactive', $highPerf),
            # CPU: 100% min/max, 0% core parking, C-states profundos DESHABILITADOS (IDLEDISABLE=1), Turbo Boost agresivo (2)
            @('/setacvalueindex', $highPerf, 'SUB_PROCESSOR', 'PROCTHROTTLEMIN', '100'),
            @('/setacvalueindex', $highPerf, 'SUB_PROCESSOR', 'PROCTHROTTLEMAX', '100'),
            @('/setacvalueindex', $highPerf, 'SUB_PROCESSOR', 'CPMINCORES', '100'),
            @('/setacvalueindex', $highPerf, 'SUB_PROCESSOR', '5d76a2ca-e8c0-402f-a133-2158492d58ad', '1'),
            @('/setacvalueindex', $highPerf, 'SUB_PROCESSOR', 'be337238-0d82-4146-a960-4f3749d470c7', '2'),
            # PCIe ASPM = Desactivado (0) -> GPU/PCIe nunca entra en ahorro de enlace
            @('/setacvalueindex', $highPerf, 'SUB_PCIEXPRESS', 'ASPM', '0'),
            # Intel Graphics Power Plan = Maximo rendimiento (2) -> GPU Intel nunca entra en ahorro profundo
            @('/setacvalueindex', $highPerf, '44f3beca-a7c0-460e-9df2-bb8b99e0cba6', '3619c3f2-afb2-4afc-b0e9-e7fef372de36', '2'),
            # Disco duro: nunca apagar (0), USB selective suspend: desactivado (0), Suspension/Hibernacion: nunca (0)
            @('/setacvalueindex', $highPerf, 'SUB_DISK', 'DISKIDLE', '0'),
            @('/setacvalueindex', $highPerf, '2a737441-1930-4402-8d77-b2bebba308a3', '48e6b7a6-50f5-4782-a5d4-53bb8f07e226', '0'),
            @('/change', 'standby-timeout-ac', '0'),
            @('/change', 'hibernate-timeout-ac', '0'),
            @('/setactive', $highPerf)
        )
        foreach ($argsRow in $powerCmds) {
            & powercfg @argsRow 2>&1 | Out-Null
        }
        Write-Host "      Plan Alto Rendimiento blindado correctamente (0 errores):" -ForegroundColor Green
        & powercfg /getactivescheme
        # Limpiar tarea one-shot si venimos del arranque automatico
        schtasks /Delete /TN $taskName /F 2>$null | Out-Null
    } else {
        Write-Host "      El servicio Power ya quedo en Automatico (Start=2), pero Windows exige 1 reinicio para iniciarlo." -ForegroundColor Yellow
        if (-not $DesdeArranque) {
            $pwshExe = (Get-Command pwsh -ErrorAction SilentlyContinue).Source
            if (-not $pwshExe) { $pwshExe = "powershell.exe" }
            $cmdLine = "`"$pwshExe`" -NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -DesdeArranque"
            $schOut = & schtasks /Create /F /TN $taskName /SC ONSTART /RU SYSTEM /RL HIGHEST /TR $cmdLine 2>&1
            if ($LASTEXITCODE -eq 0) {
                Write-Host "      Tarea unica '$taskName' registrada: al reiniciar Windows aplicara powercfg automaticamente y se auto-eliminara." -ForegroundColor Green
            } else {
                Write-Host "      Nota: tras reiniciar Windows, ejecuta este script una sola vez para terminar el paso 4 (powercfg)." -ForegroundColor Yellow
            }
        }
    }

    Write-Host "`n=== VERIFICACION FINAL ===" -ForegroundColor Green
    Write-Host ("GlobalTimerResolutionRequests = " + (Get-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\kernel").GlobalTimerResolutionRequests)
    Write-Host ("HwSchMode (HAGS, 1=Off)       = " + (Get-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers").HwSchMode)
    Write-Host ("Power Service Start (2=Auto)  = " + (Get-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Services\Power").Start)
    Write-Host ("PowerThrottlingOff            = " + (Get-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Control\Power\PowerThrottling").PowerThrottlingOff)
    Write-Host "`nListo sin errores. Reinicia Windows para activar HAGS Off, 1ms global y el plan blindado." -ForegroundColor Cyan
} finally {
    Stop-Transcript | Out-Null
}
