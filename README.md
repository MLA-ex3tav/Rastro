<div align="center">

<img src="assets/readme/portada-en.svg" width="100%" alt="Rastro. Your files, at full speed.">

<a href="https://github.com/MLA-ex3tav/Rastro/releases/latest/download/Rastro-Instalador.exe"><img src="assets/readme/descargar-en.svg" height="48" alt="Download for Windows"></a>

[![Latest version](https://img.shields.io/github/v/release/MLA-ex3tav/Rastro?label=version&color=0084ff)](https://github.com/MLA-ex3tav/Rastro/releases/latest) [![MIT license](https://img.shields.io/badge/license-MIT-0084ff)](LICENSE) ![Rust](https://img.shields.io/badge/Rust-Win32-0b2144?logo=rust)

[Website](https://mla-ex3tav.github.io/Rastro/) · [Español](README.es.md) · [Privacy](PRIVACIDAD.md) · [Translate it](lang/README.md)

<a href="https://mla-ex3tav.github.io/Rastro/media/promo.mp4"><img src="assets/readme/video-en.gif" width="100%" alt="Watch the Rastro promo video: 35 seconds, in Spanish, with music"></a>

</div>

**Rastro is a fast, native file explorer for Windows.** Written in Rust on plain Win32: one `.exe`, no runtime, no web view.
No account, no ads, no telemetry. It only contacts GitHub to check for updates.

## See it work

![Rastro opening folders, showing thumbnails, previewing files, searching and splitting the window](assets/demo.gif)

## How fast

<img src="assets/readme/carrera-en.svg" width="100%" alt="Open a window: Rastro 122 ms, Windows 738 ms. Copy 1,000 small files: 305 and 1,565 ms. Extract a ZIP with 500 files: 185 and 958 ms.">

Copying and extracting are the median of 15 runs. Opening is the average of three folders, with the median of 5 runs in each.

These are the cases where Rastro gains the most. Copying one very large file is limited by the disk, and Windows can still
be slightly faster there. The measurements come from [`bench/`](bench), a separate app. The website shows the latest ones,
from [`web/tasks.js`](web/tasks.js) and [`web/benchmark.js`](web/benchmark.js).

## What it does

<table>
<tr>
<td width="50%" valign="top">

### Search as you type

Results change with every key. Narrow them with filters such as `type:pdf date:week` or `type:videos size:>1gb`.

</td>
<td width="50%" valign="top">

### Preview without opening

Photos, video, music, PDF, Word, Excel, PowerPoint, Markdown, EPUB, code, SVG, fonts, Photoshop files and the contents of archives. Press <kbd>Space</kbd> to see it full size.

</td>
</tr>
<tr>
<td width="50%" valign="top">

### Copies that survive a crash

Its own copy engine, with a queue and pause. If something fails, it picks up where it left off.

</td>
<td width="50%" valign="top">

### Tabs and dual pane

<kbd>Ctrl</kbd> <kbd>T</kbd> opens a tab and <kbd>Alt</kbd> <kbd>S</kbd> splits the window. Bulk rename with <kbd>F2</kbd> and undo with <kbd>Ctrl</kbd> <kbd>Z</kbd>.

</td>
</tr>
<tr>
<td width="50%" valign="top">

### Never waits for the disk

Listing and searching run in the background, so a sleeping drive doesn't freeze the window.

</td>
<td width="50%" valign="top">

### Disk tools

See what takes up space, find duplicates, clear temporary files and uninstall programs.

</td>
</tr>
</table>

**And also**

- **Its own Recycle Bin view:** search, preview, restore and empty. Deleting can be cancelled, and it tells you which program has a file open.
- **Archives:** opens ZIP, RAR, 7z, TAR, ISO and CAB; creates ZIP.
- **Music:** plays the next song in the folder and evens out the volume.
- **Can open your folders instead of File Explorer**, and puts everything back when you turn it off or uninstall it.
- English and Spanish, plus French, German and Portuguese translations. Follows the Windows light or dark theme.

## Install

[Download the installer](https://github.com/MLA-ex3tav/Rastro/releases/latest/download/Rastro-Instalador.exe) and run it. It installs for your user only, without administrator rights.

> [!NOTE]
> The installer is not code-signed yet, so SmartScreen may warn you the first time: choose **More info → Run anyway**.
> Every release is built from this repository by GitHub Actions.

## Known limits

- The desktop, the Open and Save dialogs and special folders, including the desktop Recycle Bin icon, still belong to File Explorer, and Win+E may keep opening it.
- Office previews are close, not identical. Old `.doc`, `.xls` and `.ppt` files need Office installed.
- Password-protected and multi-part archives are not extracted.
- Videos play only if Windows has the codec.

The [Spanish README](README.es.md#límites) has the complete list, all the shortcuts and what each source file does.

## Build it

    cargo run --release
    cargo test

You need Rust and the Visual Studio C++ build tools. Issues and pull requests are welcome, in English or Spanish.

## License

[MIT](LICENSE)
