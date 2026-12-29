<#
.SYNOPSIS
    Hace el paquete MSIX para la Microsoft Store, que lo firma gratis. Necesita el SDK de Windows.
.DESCRIPTION
    En Partner Center, «Identidad del producto» da los dos valores que faltan en assets/store/identity.json:
    Package/Identity/Name -> name, y Package/Identity/Publisher (CN=...) -> publisher.
.EXAMPLE
    .\scripts\msix.ps1
    Compila y deja target\Rastro.msix, listo para subir.
.EXAMPLE
    .\scripts\msix.ps1 -Test
    Con una identidad de prueba, para instalarlo fuera de la Store.
#>
param([switch]$Test, [string]$Exe)
$ErrorActionPreference = "Stop"
$root = (Resolve-Path "$PSScriptRoot\..").Path
$store = "$root\assets\store"
$id = Get-Content "$store\identity.json" -Raw -Encoding UTF8 | ConvertFrom-Json
if ($Test) { $id.name = "Rastro.Prueba"; $id.publisher = "CN=Rastro prueba" }
if (!$id.name -or !$id.publisher) { throw "Faltan name y publisher en assets\store\identity.json (Partner Center, «Identidad del producto»)" }
if (!$Exe) {
    cargo build --release --locked --manifest-path "$root\Cargo.toml"
    if ($LASTEXITCODE) { throw "No compila" }
    # Cada equipo puede compilar en otro sitio (.cargo\local.toml).
    $Exe = "$((cargo metadata --format-version 1 --no-deps --manifest-path "$root\Cargo.toml" | ConvertFrom-Json).target_directory)\release\rastro.exe"
}
# La Store no admite versiones que empiecen por 0: 0.7.1 es la 1.7.1.0, y la 26.1229.845 es la 27.1229.845.0.
$v = [version](Select-String "$root\Cargo.toml" -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$version = "$($v.Major + 1).$($v.Minor).$($v.Build).0"
$dir = "$root\target\msix"
if (Test-Path $dir) { Remove-Item $dir -Recurse -Force }
New-Item -ItemType Directory $dir | Out-Null
Copy-Item "$store\*.png" $dir
Copy-Item $Exe "$dir\rastro.exe"
$text = Get-Content "$store\AppxManifest.xml" -Raw -Encoding UTF8
$values = @{ NAME = $id.name; PUBLISHER = $id.publisher; VERSION = $version; DISPLAY = $id.display; PUBLISHER_DISPLAY = $id.publisherDisplay }
foreach ($key in $values.Keys) { $text = $text.Replace("@$key@", [Security.SecurityElement]::Escape($values[$key])) }
[IO.File]::WriteAllText("$dir\AppxManifest.xml", $text)
$sdk = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\makeappx.exe" | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
if (!$sdk) { throw "Falta el SDK de Windows (makeappx.exe)" }
Push-Location $dir
try {
    # Para que Windows encuentre las variantes del icono.
    & "$($sdk.DirectoryName)\makepri.exe" createconfig /cf ..\priconfig.xml /dq en-US /o | Out-Null
    & "$($sdk.DirectoryName)\makepri.exe" new /pr . /cf ..\priconfig.xml /of resources.pri /o | Out-Null
    if ($LASTEXITCODE) { throw "makepri falla" }
} finally { Pop-Location }
& $sdk.FullName pack /d $dir /p "$root\target\Rastro.msix" /o
if ($LASTEXITCODE) { throw "makeappx falla" }
Write-Host "Paquete: $root\target\Rastro.msix ($version)"
