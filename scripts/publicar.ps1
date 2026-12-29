<#
.SYNOPSIS
    Numera una versión nueva con la fecha y la hora, y la deja con su commit y su etiqueta.
.DESCRIPTION
    El número es año.mesdía.horaminuto, con la hora de este PC: el 29/12/2026 a las 08:45 es la 26.1229.845.
    Sin ceros delante, que Cargo no los admite: el 5/1/2027 a las 00:07 es la 27.105.7.
    No sube nada si no se pide con -Subir. Al subir la etiqueta, GitHub compila, prueba y publica el instalador.
.EXAMPLE
    .\scripts\publicar.ps1 -Ensayo
    Dice qué número tocaría y qué commits llevaría, sin cambiar nada.
.EXAMPLE
    .\scripts\publicar.ps1
    Hace el commit y la etiqueta, solo en este PC.
.EXAMPLE
    .\scripts\publicar.ps1 -Subir
    Publica: sube la versión que esté preparada y, si no hay ninguna, la prepara antes.
#>
param([switch]$Ensayo, [switch]$Subir)
$ErrorActionPreference = "Stop"
$root = (Resolve-Path "$PSScriptRoot\..").Path
$files = "Cargo.toml", "Cargo.lock"
# Git escribe en UTF-8: sin esto, las tildes de los commits salen mal.
[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false

function Invoke-Git {
    $out = & git -C $root @args
    if ($LASTEXITCODE) { throw "Falla: git $args" }
    $out
}
# Cambia solo la versión de Rastro, y deja los saltos de línea como estaban.
function Set-Version($file, $pattern, $version) {
    $path = "$root\$file"
    $text = [IO.File]::ReadAllText($path)
    $regex = [regex]$pattern
    if ($regex.Matches($text).Count -ne 1) { throw "No se encuentra la versión en $file" }
    [IO.File]::WriteAllText($path, $regex.Replace($text, "`${1}$version`${2}"), (New-Object Text.UTF8Encoding $false))
}
function Send-Version($tag) {
    # Las dos cosas o ninguna: una etiqueta sin su commit en main publicaría algo que no está en la rama.
    Invoke-Git push --atomic origin main "refs/tags/$tag"
    Write-Host "Subida la $tag. GitHub la publica cuando pasen las pruebas: gh run list --workflow release.yml"
}

if ($Ensayo -and $Subir) { throw "-Ensayo y -Subir no van juntos" }
if ((Invoke-Git branch --show-current) -ne "main") { throw "Solo se publica desde main" }
Invoke-Git fetch --quiet --tags origin
if ([int](Invoke-Git rev-list --count main..origin/main)) { throw "En GitHub hay commits que aquí faltan: haz antes git pull" }

$current = [regex]::Match([IO.File]::ReadAllText("$root\Cargo.toml"), '(?m)^version = "([\d.]+)"').Groups[1].Value
# Una versión que se preparó y todavía no se ha subido.
$ready = Invoke-Git tag --points-at HEAD | Where-Object { $_ -eq "v$current" }
if ($ready -and !(Invoke-Git ls-remote --tags origin "refs/tags/$ready")) {
    if ($Subir) { Send-Version $ready; return }
    Write-Host "La $ready ya está preparada y sin subir. Para publicarla: .\scripts\publicar.ps1 -Subir"
    return
}

if (Invoke-Git status --porcelain -- $files) { throw "Cargo.toml o Cargo.lock tienen cambios sin guardar" }
$now = Get-Date
$version = "{0}.{1}.{2}" -f ($now.Year % 100), ($now.Month * 100 + $now.Day), ($now.Hour * 100 + $now.Minute)
# Rastro solo se actualiza a un número mayor. No lo sería con el reloj atrasado, o al repetir en el mismo minuto.
$last = @(Invoke-Git tag --list "v*" | Where-Object { $_ -match '^v\d+\.\d+\.\d+$' } | ForEach-Object { [version]$_.Substring(1) }) + [version]$current | Sort-Object | Select-Object -Last 1
if ([version]$version -le $last) { throw "La $version no es mayor que la $last. Mira el reloj del PC, o espera un minuto" }

Write-Host "Versión nueva: $version (la última es la $last)"
$from = & git -C $root describe --tags --abbrev=0 --match "v*"
if ($from) {
    Write-Host "Lleva, desde la ${from}:"
    Invoke-Git log --format="  %h %s" "$from..HEAD"
}
$pending = Invoke-Git status --porcelain --untracked-files=no
if ($pending) { Write-Warning "Estos cambios sin commit no van en la versión:`n$($pending -join "`n")" }
if ($Ensayo) { return }

$before = Invoke-Git rev-parse HEAD
try {
    Set-Version "Cargo.toml" '(?m)(^version = ")[\d.]+(")' $version
    Set-Version "Cargo.lock" '(name = "rastro"\r?\nversion = ")[\d.]+(")' $version
    cargo metadata --locked --format-version 1 --manifest-path "$root\Cargo.toml" | Out-Null
    if ($LASTEXITCODE) { throw "Cargo no acepta la versión $version" }
    # Solo estos dos archivos, aunque haya otros preparados para otro commit.
    Invoke-Git commit --quiet -m "Versión $version" -- $files
} catch {
    if ((Invoke-Git rev-parse HEAD) -eq $before) { Invoke-Git checkout --quiet HEAD -- $files }
    throw
}
Invoke-Git tag "v$version"
if ($Subir) { Send-Version "v$version"; return }
Write-Host "Hechos el commit y la etiqueta v$version, solo en este PC."
Write-Host "Para publicarla: .\scripts\publicar.ps1 -Subir"
Write-Host "Para deshacerla: git tag -d v$version; git reset --soft HEAD~1; git restore --staged --worktree Cargo.toml Cargo.lock"
