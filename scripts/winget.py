"""Escribe la ficha de winget de una versión ya publicada: python scripts/winget.py 0.7.1 CARPETA

Se comprueba con `winget validate --manifest CARPETA` y se propone en microsoft/winget-pkgs,
en manifests/m/MLA-ex3tav/Rastro/VERSIÓN, una versión en cada petición."""
import subprocess, sys, urllib.request
from pathlib import Path

version, out = sys.argv[1], Path(sys.argv[2])
REPO = "https://github.com/MLA-ex3tav/Rastro"
get = lambda url: urllib.request.urlopen(url, timeout=60).read()
tag, digest = get(f"{REPO}/releases/download/v{version}/version.txt").decode().split()
assert tag == version and len(digest) == 64
date = subprocess.check_output(["gh", "release", "view", f"v{version}", "-R", REPO, "--json", "publishedAt", "--jq", ".publishedAt"], text=True)[:10]
head = lambda kind: f"""# yaml-language-server: $schema=https://aka.ms/winget-manifest.{kind}.1.28.0.schema.json

PackageIdentifier: MLA-ex3tav.Rastro
PackageVersion: {version}
"""
tail = lambda kind: f"ManifestType: {kind}\nManifestVersion: 1.28.0\n"
files = {
    "": head("version") + "DefaultLocale: en-US\n" + tail("version"),
    ".installer": head("installer") + f"""InstallerType: exe
Scope: user
InstallModes:
- interactive
- silent
- silentWithProgress
InstallerSwitches:
  Silent: --install --silent
  SilentWithProgress: --install --silent
  Interactive: --install
UpgradeBehavior: install
ProductCode: Rastro
ReleaseDate: {date}
Installers:
- Architecture: x64
  InstallerUrl: {REPO}/releases/download/v{version}/Rastro-Instalador.exe
  InstallerSha256: {digest.upper()}
""" + tail("installer"),
    ".locale.en-US": head("defaultLocale") + f"""PackageLocale: en-US
Publisher: MLA-ex3tav
PublisherUrl: https://github.com/MLA-ex3tav
PublisherSupportUrl: {REPO}/issues
PrivacyUrl: https://mla-ex3tav.github.io/Rastro/privacidad.html
PackageName: Rastro
PackageUrl: https://mla-ex3tav.github.io/Rastro/
License: MIT
LicenseUrl: {REPO}/blob/main/LICENSE
ShortDescription: A fast, native file explorer for Windows.
Description: |-
  Rastro is a fast file explorer for Windows, written in Rust and Win32 as a single executable.
  It has tabs, dual pane, instant search, previews for code, PDF, Office documents, photos and video, its own copy engine that can resume, ZIP/RAR/7z extraction, disk usage and duplicate finder, and undo.
Moniker: rastro
Tags:
- dual-pane
- explorer
- file-explorer
- file-manager
- files
- rust
- search
- tabs
- zip
ReleaseNotesUrl: {REPO}/releases/tag/v{version}
""" + tail("defaultLocale"),
    ".locale.es-ES": head("locale") + """PackageLocale: es-ES
ShortDescription: Explorador de archivos rápido y nativo para Windows.
Description: |-
  Rastro es un explorador de archivos rápido para Windows, hecho en Rust y Win32 en un solo ejecutable.
  Tiene pestañas, dos paneles, búsqueda instantánea, vista previa de código, PDF, Office, fotos y vídeo, copias que se pueden reanudar, extracción de ZIP, RAR y 7z, uso del disco, duplicados y deshacer.
""" + tail("locale"),
}
out.mkdir(parents=True, exist_ok=True)
for name, text in files.items():
    (out / f"MLA-ex3tav.Rastro{name}.yaml").write_text(text, encoding="utf-8", newline="\n")
print(out, version, digest)
