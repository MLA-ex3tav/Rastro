<#
.EXAMPLE
    .\scripts\perf-bot.ps1 -WindowsOnly
    Compila en release y mide 30 aperturas en Windows con Python 3.9+. Actualiza web/benchmark.js localmente.
.EXAMPLE
    .\scripts\perf-bot.ps1 -WindowsOnly -RastroExe "C:\Ruta\rastro.exe" -PublishWindows
    Usa un ejecutable existente y publica solo las mediciones en main para activar GitHub Pages.
.SYNOPSIS
    Bot de rendimiento para Rastro. Ejecuta las pruebas de rendimiento, guarda el historial,
    compara contra la linea base (perf/baseline.json) y genera perf/latest-report.md.

.EXAMPLE
    .\scripts\perf-bot.ps1
    Ejecuta todas las pruebas de rendimiento y compara contra la linea base.

.EXAMPLE
    .\scripts\perf-bot.ps1 -UpdateBaseline
    Ejecuta las pruebas y guarda el resultado como nueva linea base.

.EXAMPLE
    .\scripts\perf-bot.ps1 -Watch
    Modo bot local: vigila cambios en src/ y Cargo.toml y re-ejecuta las pruebas automaticamente.

.EXAMPLE
    .\scripts\perf-bot.ps1 -InstallTask
    Registra una tarea programada en Windows (RastroPerfBot) para ejecutar el bot automaticamente cada dia.
#>
[CmdletBinding()]
param(
    [switch]$WindowsOnly,
    [string]$RastroExe,
    [switch]$PublishWindows,
    [switch]$UpdateBaseline,
    [switch]$Watch,
    [switch]$FailOnRegression,
    [switch]$SkipBinarySize,
    [double]$ThresholdPct = 20.0,
    [double]$IoThresholdPct = 50.0,
    [double]$MinDeltaMs = 5.0,
    [string]$Filter = "",
    [switch]$InstallTask,
    [switch]$UninstallTask
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$PerfDir = Join-Path $RepoRoot "perf"
$BaselinePath = Join-Path $PerfDir "baseline.json"
$HistoryPath = Join-Path $PerfDir "history.jsonl"
$LatestJsonPath = Join-Path $PerfDir "latest.json"
$ReportPath = Join-Path $PerfDir "latest-report.md"

# Interactive desktop only. The Rust microbenchmarks cannot measure Explorer.
if ($PublishWindows -and -not $WindowsOnly) { throw "Use -WindowsOnly -PublishWindows" }
if ($WindowsOnly) {
    if ($Watch -or $InstallTask -or $UninstallTask) { throw "Run window tests from an interactive desktop" }
    Push-Location $RepoRoot
    try {
        if ($PublishWindows) {
            $branch = git branch --show-current
            $base = git rev-parse HEAD
            $remote = git ls-remote origin refs/heads/main
            if ($branch -ne 'main' -or !$remote -or ($remote -split '\s+')[0] -ne $base) {
                throw "Sync main with origin before publishing"
            }
            if (git status --porcelain -- web/benchmark.js) { throw "Existing changes to web/benchmark.js" }
        }
        if (!$RastroExe) {
            cargo build --release --locked
            if ($LASTEXITCODE) { throw "Build failed" }
            $RastroExe = "target/release/rastro.exe"
        }
        python scripts/measure-windows.py $RastroExe
        if ($LASTEXITCODE) { throw "Window test failed" }
        if ($PublishWindows) {
            if ((git rev-parse HEAD) -ne $base -or (git branch --show-current) -ne 'main') { throw "Branch changed during test" }
            git commit --only -m "Actualizar mediciones de apertura de ventanas" -- web/benchmark.js
            if ($LASTEXITCODE) { throw "Commit failed" }
            $result = git rev-parse HEAD
            git push origin "${result}:refs/heads/main"
            if ($LASTEXITCODE) { throw "Push failed" }
        }
    } finally { Pop-Location }
    exit 0
}
if ($InstallTask) {
    $taskName = "RastroPerfBot"
    $scriptPath = Join-Path $RepoRoot "scripts\perf-bot.ps1"
    $action = New-ScheduledTaskAction -Execute "powershell.exe" -Argument "-NoProfile -ExecutionPolicy Bypass -File `"$scriptPath`"" -WorkingDirectory $RepoRoot
    $trigger = New-ScheduledTaskTrigger -Daily -At 3:00AM
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable
    Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Settings $settings -Description "Bot automatico de pruebas de rendimiento de Rastro" -Force | Out-Null
    Write-Host "[OK] Tarea programada '$taskName' instalada (diaria a las 03:00)." -ForegroundColor Green
    exit 0
}

if ($UninstallTask) {
    $taskName = "RastroPerfBot"
    if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
        Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
        Write-Host "[OK] Tarea programada '$taskName' eliminada." -ForegroundColor Yellow
    } else {
        Write-Host "[INFO] La tarea '$taskName' no estaba registrada."
    }
    exit 0
}

function Get-GitMeta {
    $commit = "unknown"
    $branch = "unknown"
    try {
        $commit = (git -C $RepoRoot rev-parse --short HEAD 2>$null).Trim()
        $branch = (git -C $RepoRoot rev-parse --abbrev-ref HEAD 2>$null).Trim()
    } catch {}
    return @{ commit = $commit; branch = $branch }
}

function Format-Ms([double]$ms) {
    if ($ms -ge 1000.0) {
        return "{0:N2} s" -f ($ms / 1000.0)
    }
    return "{0:N1} ms" -f $ms
}

function Invoke-PerfRun {
    New-Item -ItemType Directory -Force -Path $PerfDir | Out-Null

    $tmpOut = Join-Path ([System.IO.Path]::GetTempPath()) ("rastro-perf-out-{0}.jsonl" -f $PID)
    if (Test-Path $tmpOut) { Remove-Item -Force $tmpOut }

    $testFilter = if ([string]::IsNullOrWhiteSpace($Filter)) { "perf::" } else { "perf::$Filter" }
    Write-Host ""
    Write-Host "=== Rastro Perf Bot ===" -ForegroundColor Cyan
    Write-Host "Ejecutando pruebas de rendimiento ($testFilter) en modo release..."

    $prevEnv = $env:RASTRO_PERF_OUT
    $env:RASTRO_PERF_OUT = $tmpOut
    Push-Location $RepoRoot
    try {
        & cargo test --release $testFilter -- --ignored --nocapture --test-threads=1
        $exitCode = $LASTEXITCODE
    } finally {
        Pop-Location
        if ($null -eq $prevEnv) {
            Remove-Item Env:RASTRO_PERF_OUT -ErrorAction SilentlyContinue
        } else {
            $env:RASTRO_PERF_OUT = $prevEnv
        }
    }

    if ($exitCode -ne 0) {
        if (Test-Path $tmpOut) { Remove-Item -Force $tmpOut }
        throw "cargo test fallo con codigo $exitCode"
    }

    $results = @()
    if (Test-Path $tmpOut) {
        foreach ($line in (Get-Content -Path $tmpOut -Encoding UTF8)) {
            $trimmed = $line.Trim()
            if ($trimmed.Length -gt 0) {
                $results += ($trimmed | ConvertFrom-Json)
            }
        }
        Remove-Item -Force $tmpOut
    }

    if ($results.Count -eq 0) {
        throw "No se recibieron metricas de rendimiento. Revisa el filtro '$testFilter'."
    }

    $binarySizeMb = $null
    $exePath = Join-Path $RepoRoot "target\release\rastro.exe"
    if (-not $SkipBinarySize -and (Test-Path $exePath)) {
        $binarySizeMb = [Math]::Round((Get-Item $exePath).Length / 1MB, 2)
    }

    $git = Get-GitMeta
    $timestamp = (Get-Date).ToString("o")
    $cpuName = try { (Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Name).Trim() } catch { $env:PROCESSOR_IDENTIFIER }

    $baselineMap = @{}
    if (Test-Path $BaselinePath) {
        $baseObj = Get-Content -Path $BaselinePath -Raw -Encoding UTF8 | ConvertFrom-Json
        foreach ($item in $baseObj.results) {
            $baselineMap[$item.name] = $item
        }
    }

    $regressions = @()
    $improvements = @()
    $rows = @()

    foreach ($r in $results) {
        $med = [double]$r.median_ms
        $min = [double]$r.min_ms
        $kind = if ($r.PSObject.Properties["kind"] -and $r.kind) { [string]$r.kind } else { "cpu" }
        $limitPct = if ($kind -eq "io") { $IoThresholdPct } else { $ThresholdPct }
        $baseMed = $null
        $deltaPct = $null
        $status = "OK"

        if ($baselineMap.ContainsKey($r.name)) {
            $baseMed = [double]$baselineMap[$r.name].median_ms
            if ($baseMed -gt 0) {
                $deltaMs = $med - $baseMed
                $deltaPct = (($med - $baseMed) / $baseMed) * 100.0
                if ($deltaPct -gt $limitPct -and $deltaMs -ge $MinDeltaMs) {
                    $status = "REGRESION"
                    $regressions += $r.name
                } elseif ($deltaPct -lt -$ThresholdPct -and ([Math]::Abs($deltaMs) -ge $MinDeltaMs)) {
                    $status = "MEJORA"
                    $improvements += $r.name
                }
            }
        } else {
            $status = "NUEVO"
        }

        $rows += [PSCustomObject]@{
            name         = $r.name
            label        = $r.label
            kind         = $kind
            median_ms    = [Math]::Round($med, 3)
            min_ms       = [Math]::Round($min, 3)
            mean_ms      = [Math]::Round([double]$r.mean_ms, 3)
            iterations   = [int]$r.iterations
            detail       = $r.detail
            baseline_ms  = if ($null -ne $baseMed) { [Math]::Round($baseMed, 3) } else { $null }
            delta_pct    = if ($null -ne $deltaPct) { [Math]::Round($deltaPct, 1) } else { $null }
            status       = $status
        }
    }

    $snapshot = [PSCustomObject]@{
        timestamp        = $timestamp
        commit           = $git.commit
        branch           = $git.branch
        machine          = $env:COMPUTERNAME
        cpu              = $cpuName
        binary_size_mb   = $binarySizeMb
        threshold_pct    = $ThresholdPct
        io_threshold_pct = $IoThresholdPct
        regressions      = $regressions.Count
        results          = $rows
    }

    $snapshotJson = $snapshot | ConvertTo-Json -Depth 6
    [System.IO.File]::WriteAllText($LatestJsonPath, $snapshotJson, [System.Text.UTF8Encoding]::new($false))

    $historyLine = ($snapshot | ConvertTo-Json -Depth 6 -Compress)
    Add-Content -Path $HistoryPath -Value $historyLine -Encoding UTF8

    if ($UpdateBaseline) {
        [System.IO.File]::WriteAllText($BaselinePath, $snapshotJson, [System.Text.UTF8Encoding]::new($false))
        Write-Host "[OK] Linea base actualizada en perf/baseline.json" -ForegroundColor Green
    }

    # Generar reporte Markdown
    $md = New-Object System.Collections.Generic.List[string]
    $md.Add("<!-- rastro-perf-bot -->")
    $md.Add("## Reporte de rendimiento — Rastro")
    $md.Add("")
    $metaLine = "**Fecha:** ``$timestamp`` | **Rama:** ``$($git.branch)`` | **Commit:** ``$($git.commit)``"
    if ($null -ne $binarySizeMb) {
        $metaLine += " | **rastro.exe:** ``$binarySizeMb MB``"
    }
    $md.Add($metaLine)
    $md.Add("**Equipo:** $cpuName | **Umbral:** +$ThresholdPct% CPU / +$IoThresholdPct% Disco (min. $MinDeltaMs ms)")
    $md.Add("")
    $md.Add("| Prueba | Mediana | Min | Base | Cambio | Estado |")
    $md.Add("|---|---:|---:|---:|---:|---|")

    foreach ($row in $rows) {
        $medStr = Format-Ms $row.median_ms
        $minStr = Format-Ms $row.min_ms
        $baseStr = if ($null -ne $row.baseline_ms) { Format-Ms $row.baseline_ms } else { "—" }
        $deltaStr = if ($null -ne $row.delta_pct) {
            if ($row.delta_pct -ge 0) { "+$($row.delta_pct)%" } else { "$($row.delta_pct)%" }
        } else { "—" }
        $badge = switch ($row.status) {
            "REGRESION" { "REGRESION" }
            "MEJORA"    { "MEJORA" }
            "NUEVO"     { "NUEVO" }
            default     { "OK" }
        }
        $md.Add("| $($row.label) | **$medStr** | $minStr | $baseStr | $deltaStr | $badge |")
    }

    $md.Add("")
    if ($regressions.Count -gt 0) {
        $md.Add("> **Alerta:** Se detectaron **$($regressions.Count)** regresiones: ``$($regressions -join ', ')``.")
    } elseif ($improvements.Count -gt 0) {
        $md.Add("> **Bien:** Sin regresiones y **$($improvements.Count)** mejoras: ``$($improvements -join ', ')``.")
    } else {
        $md.Add("> **OK:** Sin regresiones respecto a la linea base.")
    }

    [System.IO.File]::WriteAllLines($ReportPath, $md, [System.Text.UTF8Encoding]::new($false))

    Write-Host ""
    foreach ($row in $rows) {
        $color = switch ($row.status) {
            "REGRESION" { "Red" }
            "MEJORA"    { "Green" }
            "NUEVO"     { "Cyan" }
            default     { "Gray" }
        }
        $deltaText = if ($null -ne $row.delta_pct) {
            if ($row.delta_pct -ge 0) { "+$($row.delta_pct)%" } else { "$($row.delta_pct)%" }
        } else { "nuevo" }
        Write-Host ("  [{0,-9}] {1,-36} {2,9}  ({3})" -f $row.status, $row.label, (Format-Ms $row.median_ms), $deltaText) -ForegroundColor $color
    }
    Write-Host ""
    Write-Host "Reporte guardado en: $ReportPath" -ForegroundColor Cyan

    if ($FailOnRegression -and $regressions.Count -gt 0) {
        Write-Error "Fallo por regresion de rendimiento en: $($regressions -join ', ')"
        exit 1
    }
}

if (-not $Watch) {
    Invoke-PerfRun
    exit 0
}

# Modo bot local continuo (-Watch)
Write-Host "=== Rastro Perf Bot (modo vigilancia) ===" -ForegroundColor Cyan
Write-Host "Vigilando cambios en src/ y Cargo.toml. Pulsa Ctrl+C para detener." -ForegroundColor Yellow

function Get-SourceStamp {
    $files = @()
    $cargo = Join-Path $RepoRoot "Cargo.toml"
    if (Test-Path $cargo) { $files += Get-Item $cargo }
    $srcDir = Join-Path $RepoRoot "src"
    if (Test-Path $srcDir) {
        $files += Get-ChildItem -Path $srcDir -Recurse -File -Filter "*.rs"
    }
    $latest = ($files | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1)
    if ($null -eq $latest) { return "" }
    return "$($files.Count)|$($latest.FullName)|$($latest.LastWriteTimeUtc.Ticks)"
}

$lastStamp = Get-SourceStamp
try {
    Invoke-PerfRun
} catch {
    Write-Host "[ERROR] $_" -ForegroundColor Red
}

while ($true) {
    Start-Sleep -Seconds 2
    $stamp = Get-SourceStamp
    if ($stamp -ne $lastStamp) {
        Write-Host "[BOT] Cambio detectado, esperando 3s a que termines de guardar..." -ForegroundColor Yellow
        Start-Sleep -Seconds 3
        $lastStamp = Get-SourceStamp
        try {
            Invoke-PerfRun
        } catch {
            Write-Host "[ERROR] $_" -ForegroundColor Red
        }
    }
}
