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
    Ejecuta todas las pruebas de rendimiento (CPU, SSD y HDD si hay uno conectado) y compara contra la linea base.

.EXAMPLE
    .\scripts\perf-bot.ps1 -SkipHdd
    Ejecuta solo las pruebas de CPU y SSD.

.EXAMPLE
    .\scripts\perf-bot.ps1 -SsdDir "C:\Temp" -HddDir "D:\Temp"
    Especifica manualmente las rutas base para SSD y HDD.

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
    [string]$SsdDir = "",
    [string]$HddDir = "",
    [switch]$SkipHdd,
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

function Get-StorageVolumes {
    $out = @()
    try {
        $physMap = @{}
        foreach ($pd in (Get-PhysicalDisk -ErrorAction SilentlyContinue)) {
            $physMap["$($pd.DeviceId)"] = $pd
        }
        foreach ($part in (Get-Partition -ErrorAction SilentlyContinue | Where-Object { $_.DriveLetter })) {
            $letter = [string]$part.DriveLetter
            $vol = Get-Volume -DriveLetter $letter -ErrorAction SilentlyContinue
            if ($null -eq $vol -or $vol.DriveType -ne 'Fixed') { continue }
            $pd = $physMap["$($part.DiskNumber)"]
            $media = if ($pd -and $pd.MediaType) { [string]$pd.MediaType } else { "Unspecified" }
            $name = if ($pd -and $pd.FriendlyName) { [string]$pd.FriendlyName } else { "Disco $($part.DiskNumber)" }
            $out += [PSCustomObject]@{
                Letter = $letter
                Media  = $media
                Name   = $name
                FreeGB = [Math]::Round($vol.SizeRemaining / 1GB, 1)
            }
        }
    } catch {}
    return $out
}

function Resolve-DiskTarget([string]$ExplicitDir, [string]$WantedMedia, $Volumes) {
    if (-not [string]::IsNullOrWhiteSpace($ExplicitDir)) {
        $root = [System.IO.Path]::GetPathRoot((Resolve-Path -LiteralPath $ExplicitDir -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Path -ErrorAction SilentlyContinue))
        if (-not $root) { $root = [System.IO.Path]::GetPathRoot($ExplicitDir) }
        $letter = if ($root) { $root.Substring(0, 1).ToUpperInvariant() } else { "?" }
        $vol = $Volumes | Where-Object { $_.Letter -eq $letter } | Select-Object -First 1
        $label = if ($vol) { "${letter}: ($($vol.Name))" } else { $ExplicitDir }
        return [PSCustomObject]@{ BaseDir = $ExplicitDir; Label = $label; Letter = $letter }
    }
    if ($WantedMedia -eq "SSD") {
        $tempDir = [System.IO.Path]::GetTempPath()
        $tempLetter = $tempDir.Substring(0, 1).ToUpperInvariant()
        $tempVol = $Volumes | Where-Object { $_.Letter -eq $tempLetter } | Select-Object -First 1
        if ($tempVol -and $tempVol.Media -eq "SSD") {
            return [PSCustomObject]@{ BaseDir = $tempDir; Label = "${tempLetter}: ($($tempVol.Name))"; Letter = $tempLetter }
        }
    }
    $picked = $Volumes | Where-Object { $_.Media -eq $WantedMedia -and $_.FreeGB -ge 2.0 } | Sort-Object Letter | Select-Object -First 1
    if ($picked) {
        return [PSCustomObject]@{ BaseDir = "$($picked.Letter):\"; Label = "$($picked.Letter): ($($picked.Name))"; Letter = $picked.Letter }
    }
    if ($WantedMedia -eq "SSD") {
        $tempDir = [System.IO.Path]::GetTempPath()
        $tempLetter = $tempDir.Substring(0, 1).ToUpperInvariant()
        $tempVol = $Volumes | Where-Object { $_.Letter -eq $tempLetter } | Select-Object -First 1
        $label = if ($tempVol) { "${tempLetter}: ($($tempVol.Name))" } else { "${tempLetter}:" }
        return [PSCustomObject]@{ BaseDir = $tempDir; Label = $label; Letter = $tempLetter }
    }
    return $null
}

function Invoke-CargoPerf([string[]]$TestFilters, [string]$WorkDir, [string]$TagLabel) {
    $tmpOut = Join-Path ([System.IO.Path]::GetTempPath()) ("rastro-perf-out-{0}-{1}.jsonl" -f $PID, [Guid]::NewGuid().ToString("N").Substring(0, 8))
    if (Test-Path $tmpOut) { Remove-Item -Force $tmpOut }

    $runDir = Join-Path $WorkDir ("rastro-perf-run-{0}" -f $PID)
    New-Item -ItemType Directory -Force -Path $runDir | Out-Null

    $prevOut = $env:RASTRO_PERF_OUT
    $prevDir = $env:RASTRO_PERF_DIR
    $env:RASTRO_PERF_OUT = $tmpOut
    $env:RASTRO_PERF_DIR = $runDir
    Push-Location $RepoRoot
    try {
        $cargoArgs = @("test", "--release", "--", "--ignored", "--nocapture", "--test-threads=1") + $TestFilters
        & cargo @cargoArgs | Out-Host
        $exitCode = $LASTEXITCODE
    } finally {
        Pop-Location
        if ($null -eq $prevOut) { Remove-Item Env:RASTRO_PERF_OUT -ErrorAction SilentlyContinue } else { $env:RASTRO_PERF_OUT = $prevOut }
        if ($null -eq $prevDir) { Remove-Item Env:RASTRO_PERF_DIR -ErrorAction SilentlyContinue } else { $env:RASTRO_PERF_DIR = $prevDir }
        if (Test-Path $runDir) { Remove-Item -Recurse -Force $runDir -ErrorAction SilentlyContinue }
    }

    if ($exitCode -ne 0) {
        if (Test-Path $tmpOut) { Remove-Item -Force $tmpOut }
        throw "cargo test ($TagLabel) fallo con codigo $exitCode"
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
    return $results
}

function Invoke-PerfRun {
    New-Item -ItemType Directory -Force -Path $PerfDir | Out-Null

    $volumes = Get-StorageVolumes
    $ssdTarget = Resolve-DiskTarget -ExplicitDir $SsdDir -WantedMedia "SSD" -Volumes $volumes
    $hddTarget = if ($SkipHdd) { $null } else { Resolve-DiskTarget -ExplicitDir $HddDir -WantedMedia "HDD" -Volumes $volumes }

    $testFilter = if ([string]::IsNullOrWhiteSpace($Filter)) { "perf::" } else { "perf::$Filter" }
    Write-Host ""
    Write-Host "=== Rastro Perf Bot ===" -ForegroundColor Cyan
    Write-Host "SSD: $($ssdTarget.Label)"
    if ($hddTarget) {
        Write-Host "HDD: $($hddTarget.Label)"
    } else {
        Write-Host "HDD: (no detectado u omitido)" -ForegroundColor DarkGray
    }
    Write-Host "Ejecutando pruebas de CPU y SSD ($testFilter) en modo release..."

    $firstPass = @(Invoke-CargoPerf -TestFilters @($testFilter) -WorkDir $ssdTarget.BaseDir -TagLabel "CPU+SSD")
    if ($firstPass.Count -eq 0) {
        throw "No se recibieron metricas de rendimiento. Revisa el filtro '$testFilter'."
    }

    $tagged = @()
    $ioNames = @()
    foreach ($r in $firstPass) {
        $kind = if ($r.PSObject.Properties["kind"] -and $r.kind) { [string]$r.kind } else { "cpu" }
        $storage = if ($kind -eq "io") { "ssd" } else { "cpu" }
        if ($kind -eq "io") {
            $ioNames += [string]$r.name
        }
        $tagged += [PSCustomObject]@{ raw = $r; kind = $kind; storage = $storage }
    }

    # Entre los dos discos: solo tienen sentido al medir el HDD.
    $ioNames += @("copy_cold_to_ssd", "copy_cold_from_ssd") | Where-Object { $_.StartsWith($Filter) }
    if ($hddTarget -and $ioNames.Count -gt 0) {
        $hddFilters = $ioNames | ForEach-Object { "perf::$_" } | Select-Object -Unique
        Write-Host "Ejecutando pruebas de disco en HDD ($($hddTarget.Label))..."
        $hddPass = @(Invoke-CargoPerf -TestFilters $hddFilters -WorkDir $hddTarget.BaseDir -TagLabel "HDD")
        foreach ($r in $hddPass) {
            $kind = if ($r.PSObject.Properties["kind"] -and $r.kind) { [string]$r.kind } else { "io" }
            if ($kind -eq "io") {
                $tagged += [PSCustomObject]@{ raw = $r; kind = $kind; storage = "hdd" }
            }
        }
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

    foreach ($entry in $tagged) {
        $r = $entry.raw
        $kind = $entry.kind
        $storage = $entry.storage
        $key = if ($storage -eq "cpu") { [string]$r.name } else { "$($r.name)_$storage" }
        $med = [double]$r.median_ms
        $min = [double]$r.min_ms
        $limitPct = if ($kind -eq "io") { $IoThresholdPct } else { $ThresholdPct }
        $baseMed = $null
        $deltaPct = $null
        $status = "OK"

        $baseItem = $null
        if ($baselineMap.ContainsKey($key)) {
            $baseItem = $baselineMap[$key]
        } elseif ($storage -eq "ssd" -and $baselineMap.ContainsKey($r.name)) {
            # Compatibilidad con lineas base anteriores que no separaban SSD/HDD.
            $baseItem = $baselineMap[$r.name]
        }

        if ($null -ne $baseItem) {
            $baseMed = [double]$baseItem.median_ms
            if ($baseMed -gt 0) {
                $deltaMs = $med - $baseMed
                $deltaPct = (($med - $baseMed) / $baseMed) * 100.0
                if ($deltaPct -gt $limitPct -and $deltaMs -ge $MinDeltaMs) {
                    $status = "REGRESION"
                    $regressions += $key
                } elseif ($deltaPct -lt -$ThresholdPct -and ([Math]::Abs($deltaMs) -ge $MinDeltaMs)) {
                    $status = "MEJORA"
                    $improvements += $key
                }
            }
        } else {
            $status = "NUEVO"
        }

        $rows += [PSCustomObject]@{
            name         = $key
            base_name    = [string]$r.name
            label        = [string]$r.label
            kind         = $kind
            storage      = $storage
            median_ms    = [Math]::Round($med, 3)
            min_ms       = [Math]::Round($min, 3)
            mean_ms      = [Math]::Round([double]$r.mean_ms, 3)
            iterations   = [int]$r.iterations
            detail       = [string]$r.detail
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
        ssd_disk         = $ssdTarget.Label
        hdd_disk         = if ($hddTarget) { $hddTarget.Label } else { $null }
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

    $cpuRows = @($rows | Where-Object { $_.storage -eq "cpu" })
    $ssdRows = @($rows | Where-Object { $_.storage -eq "ssd" })
    $hddRows = @($rows | Where-Object { $_.storage -eq "hdd" })
    $ssdByBase = @{}
    foreach ($sr in $ssdRows) { $ssdByBase[$sr.base_name] = $sr }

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
    $diskMeta = "**SSD:** $($ssdTarget.Label)"
    if ($hddTarget) { $diskMeta += " | **HDD:** $($hddTarget.Label)" }
    $md.Add("**Equipo:** $cpuName | $diskMeta")
    $md.Add("**Umbral:** +$ThresholdPct% CPU / +$IoThresholdPct% Disco (min. $MinDeltaMs ms)")

    $addSection = {
        param([string]$Title, $SectionRows)
        if ($SectionRows.Count -eq 0) { return }
        $md.Add("")
        $md.Add("### $Title")
        $md.Add("")
        $md.Add("| Prueba | Mediana | Min | Base | Cambio | Estado |")
        $md.Add("|---|---:|---:|---:|---:|---|")
        foreach ($row in $SectionRows) {
            $medStr = Format-Ms $row.median_ms
            $minStr = Format-Ms $row.min_ms
            $baseStr = if ($null -ne $row.baseline_ms) { Format-Ms $row.baseline_ms } else { "—" }
            $deltaStr = if ($null -ne $row.delta_pct) {
                if ($row.delta_pct -ge 0) { "+$($row.delta_pct)%" } else { "$($row.delta_pct)%" }
            } else { "—" }
            $md.Add("| $($row.label) | **$medStr** | $minStr | $baseStr | $deltaStr | $($row.status) |")
        }
    }

    & $addSection "CPU" $cpuRows
    & $addSection "Disco SSD — $($ssdTarget.Label)" $ssdRows
    if ($hddTarget) {
        & $addSection "Disco HDD — $($hddTarget.Label)" $hddRows
    }

    if ($ssdRows.Count -gt 0 -and $hddRows.Count -gt 0) {
        $md.Add("")
        $md.Add("### Comparativa SSD vs HDD")
        $md.Add("")
        $md.Add("| Prueba | SSD | HDD | Relacion |")
        $md.Add("|---|---:|---:|---:|")
        foreach ($hr in $hddRows) {
            $sr = $ssdByBase[$hr.base_name]
            if ($sr -and $sr.median_ms -gt 0) {
                $ratio = "{0:N1}x" -f ($hr.median_ms / $sr.median_ms)
                $md.Add("| $($hr.label) | **$(Format-Ms $sr.median_ms)** | $(Format-Ms $hr.median_ms) | $ratio |")
            }
        }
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

    $printSection = {
        param([string]$Title, $SectionRows)
        if ($SectionRows.Count -eq 0) { return }
        Write-Host ""
        Write-Host "  -- $Title --" -ForegroundColor Cyan
        foreach ($row in $SectionRows) {
            $color = switch ($row.status) {
                "REGRESION" { "Red" }
                "MEJORA"    { "Green" }
                "NUEVO"     { "Cyan" }
                default     { "Gray" }
            }
            $deltaText = if ($null -ne $row.delta_pct) {
                if ($row.delta_pct -ge 0) { "+$($row.delta_pct)%" } else { "$($row.delta_pct)%" }
            } else { "nuevo" }
            $extra = ""
            if ($row.storage -eq "hdd" -and $ssdByBase.ContainsKey($row.base_name) -and $ssdByBase[$row.base_name].median_ms -gt 0) {
                $ratio = $row.median_ms / $ssdByBase[$row.base_name].median_ms
                $extra = "  [{0:N1}x vs SSD]" -f $ratio
            }
            Write-Host ("  [{0,-9}] {1,-36} {2,9}  ({3}){4}" -f $row.status, $row.label, (Format-Ms $row.median_ms), $deltaText, $extra) -ForegroundColor $color
        }
    }

    & $printSection "CPU" $cpuRows
    & $printSection "SSD ($($ssdTarget.Label))" $ssdRows
    if ($hddTarget) {
        & $printSection "HDD ($($hddTarget.Label))" $hddRows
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
