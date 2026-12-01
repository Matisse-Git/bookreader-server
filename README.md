# BookReader Server

A small home server that streams your manga, comics and magazines from a Windows PC to the
[BookReader](https://github.com/Matisse-Git/bookreader) app on iPhone and iPad. New series and
volumes show up in the app within seconds, and your reading progress, bookmarks and edits stay in
sync across devices.

## Install

1. Download `BookReaderServerSetup-x.y.z.exe` from the [latest release](https://github.com/Matisse-Git/bookreader-server/releases/latest).
2. Run it. The installer is not code-signed, so Windows SmartScreen may warn you: choose
   **More info › Run anyway**.
3. The setup page opens at <http://localhost:7878>. Pick your book folder and a password.
4. In BookReader, open **Library › Add Home Server** and scan the QR code on the **Devices** tab.

## Starting and stopping

BookReader Server works like Plex: it's a program with an icon in the taskbar's notification area.

- **Open it** from the Start menu and the server starts. It also opens by itself when you sign in;
  turn that off with **Start When I Sign In** in the icon's menu.
- **Click the icon** for the status page. Its menu shows whether the server is running, checks for and
  installs updates, and restarts the server.
- **Stop Server and Exit** stops the server until you open the program again.

The server itself runs as the Windows service **BookReader Server**, which the program starts and stops.

## Organising your books

```
D:\BookServer\             ← the book folder
  Manga\                   ← each folder here is a library
    Berserk\               ← one folder per series
      Volume 01.cbz        ← a volume: CBZ/ZIP, CBR/RAR, CB7/7Z, PDF, EPUB, or a folder of images
      Volume 02\
  Magazines\
    Weekly Shonen Jump\
      2026 Issue 52.cbz    ← issues are recognised and shown as "2026 · #52"
```

* `ComicInfo.xml` inside an archive overrides the series name, number and title.
* The server never renames, moves or changes your files. Renames, merges and number fixes made in
  the app are stored in its own database. The only exceptions are uploads from the app and
  **Delete from PC**, which moves the series folder to the Recycle Bin.
* Pages are served at full quality. PDF pages are rendered on the PC.

## Away from home

Install [Tailscale](https://tailscale.com) on the PC and on your iPhone/iPad. The pairing QR code
includes the PC's Tailscale name, so the app reaches it anywhere. Nothing is exposed to the
internet.

## Forgot the password?

On the server PC, open **Start › BookReader Server › Reset Password**. Resetting only works on the PC
itself; paired devices stay paired.

## Where things are

| What | Where |
| --- | --- |
| Program | `C:\Program Files\BookReader Server` |
| Database, cache, logs, daily backups (last 7) | `C:\ProgramData\BookReader Server` |
| Settings page | <http://localhost:7878> |

Uninstalling keeps your data unless you choose to delete it.

## Command line

```
bookreader-server run [--root D:\Books] [--port 7878] [--data <folder>]   run in a console window
bookreader-server service install|uninstall|start|stop
bookreader-tray [--open]                                                  the program and its icon
bookreader-server config [--root D:\Books]                                show or change settings
```

## Building

Needs Rust 1.92 or newer with the MSVC toolchain.

```
cargo test
cargo build --release
```

Pushing a `v*` tag builds the installer on GitHub Actions (Inno Setup) with
[PDFium](https://github.com/bblanchon/pdfium-binaries) bundled, and publishes it as a release.
