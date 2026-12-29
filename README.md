<img src="logo.png" width="96" alt="">

# Rastro

**A fast, native file explorer for Windows.** Written in Rust on plain Win32: one `.exe`, no runtime, no web view.

[Español](README.es.md) · [Website](https://mla-ex3tav.github.io/Rastro/) · [Privacy](PRIVACIDAD.md) · [Translate it](lang/README.md)

### [⬇ Download for Windows](https://github.com/MLA-ex3tav/Rastro/releases/latest/download/Rastro-Instalador.exe)

![Rastro opening folders, showing thumbnails, previewing files, searching and splitting the window](assets/demo.gif)

[![Watch the Rastro promo video, 35 seconds, in Spanish](assets/promo.jpg)](assets/promo.mp4)

It installs for your user only, without administrator rights. The installer is not code-signed yet, so SmartScreen may
warn you the first time: choose **More info → Run anyway**. Every release is built from this repository by GitHub Actions.

## What it does

- **Never waits for the disk.** Listing and searching run in the background, so a sleeping drive doesn't freeze the window.
- **Search as you type**, with filters such as `type:pdf date:week` or `type:videos size:>1gb`.
- **Preview without opening:** photos, video, music, PDF, Word, Excel, PowerPoint, Markdown, EPUB, code, SVG, fonts,
  Photoshop files and the contents of archives. Press Space to see it full size.
- **Its own copy engine:** queue, pause, and pick up where it left off after a crash.
- **Its own Recycle Bin view:** search, preview, restore and empty. Deleting can be cancelled, and it tells you which program has a file open.
- **Music:** plays the next song in the folder and evens out the volume.
- **Tabs and dual pane**, thumbnails, bulk rename and undo with Ctrl+Z.
- **Archives:** opens ZIP, RAR, 7z, TAR, ISO and CAB; creates ZIP.
- **Disk tools:** what takes up space, duplicate files, temporary files, and uninstalling programs.
- **Can open your folders instead of File Explorer**, and puts everything back when you turn it off or uninstall it.
- English and Spanish, plus French, German and Portuguese translations. Follows the Windows light or dark theme.

No account, no ads, no telemetry. It only contacts GitHub to check for updates.

## How fast

Median of 15 runs on one PC, Rastro 0.7.1 against the Windows 11 copy and extract:

| Task | Windows | Rastro |
| --- | ---: | ---: |
| Copy 1,000 small files | 4,972 ms | 440 ms |
| Extract a ZIP with 500 files | 5,093 ms | 232 ms |

These are the cases where Rastro gains the most. Copying one very large file is limited by the disk, and Windows can still
be slightly faster there. The measurements come from [`bench/`](bench), a separate app. The
website shows the latest ones, taken on a PC after each release; those are in
[`web/tasks.js`](web/tasks.js).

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
