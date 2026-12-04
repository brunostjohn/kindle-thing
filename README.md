# Kindle Thing

A standalone native Rust / GPUI desktop app for **macOS, Windows, and Linux (`aarch64` & `amd64`)** with a shadcn-style interface for getting comic folders and ordinary books onto a Kindle Scribe.

Everything runs locally; book contents are never uploaded anywhere.

## Platforms & releases

GitHub Actions runs a shared 6-target matrix (`.github/workflows/build.yml`) across three workflows:

- **Pull requests** (`.github/workflows/pr.yml`): tests and builds all six targets on PRs to `main`, uploading 7-day preview artifacts + checksum summary.
- **`main` pushes** (`.github/workflows/main.yml`): tests, builds, and uploads per-target artifacts plus a combined `kindle-thing-main-<sha>` bundle with `SHA256SUMS.txt` (30-day retention).
- **Tagged releases** (`.github/workflows/release.yml`): pushing a `v*` tag (e.g. `git tag v0.1.0 && git push --tags`) builds all six targets, attaches them with `99-kindle-thing.rules` and `SHA256SUMS.txt` to a GitHub Release (auto-marking `v*-*` tags as prereleases), and uploads a 90-day release artifact bundle.

| OS | Architecture | Artifact |
| --- | --- | --- |
| macOS | `aarch64` (Apple Silicon) | `Kindle-Thing-macos-aarch64.zip` (`Kindle Thing.app`) |
| macOS | `amd64` (Intel) | `Kindle-Thing-macos-amd64.zip` (`Kindle Thing.app`) |
| Windows | `amd64` (x64) | `Kindle-Thing-windows-amd64.zip` (`kindle-thing.exe`) |
| Windows | `aarch64` (ARM64) | `Kindle-Thing-windows-aarch64.zip` (`kindle-thing.exe`) |
| Linux | `amd64` (x86_64) | `Kindle-Thing-linux-amd64.AppImage` |
| Linux | `aarch64` (ARM64) | `Kindle-Thing-linux-aarch64.AppImage` |

Tag a release (e.g. `git tag v0.1.0 && git push --tags`) to publish all six artifacts and `SHA256SUMS.txt` automatically.

## Use it

1. Drop a folder of comic pages or EPUB/MOBI/AZW3/KFX files into the window. The **Comic folder** and **Book files** buttons open native file pickers too.
2. Select a book to adjust its title and author. Comic folders default to right-to-left reading; choose left-to-right for western comics.
3. Choose **Convert only** to prepare books offline, or **Convert & copy** with your Scribe connected by USB.
4. Wait for **Verified on Kindle**, then click **Eject Kindle** before unplugging.

Each selected comic folder becomes one book. Nested folders are included in natural filename order (`1`, `2`, `10`); the first image is the cover. Put the cover first, and use sortable chapter/page names. This app does not infer volume boundaries or fetch missing chapters and covers. JPG, JPEG, PNG and WebP are supported; extract archives before importing.

Smart compression detects B&W pages even with mild paper tint, gently levels washed-out ink to true `#000000` black and off-white paper to `#FFFFFF` white (skipping dark/moody scenes), and encodes them as compact 1-channel opaque grayscale JPEGs with adaptive quality (PSNR ≥ 34.5 dB). Pages with color artwork or small color accents (such as colored SFX) stay full RGB color. Dimensions and double-page spreads are preserved, and already-smaller clean JPEGs are never enlarged. Turn compression off to retain original JPEG bytes when no orientation correction is needed. PNG/WebP and rotated images are normalized to opaque JPEG.

Ordinary EPUB books are compiled locally to reflowable KFX in pure Rust (supporting EPUB 2 & 3, metadata, covers, CSS styles, headings, inline formatting, links, anchors, nested lists, native tables, RTL/Japanese vertical text, and images) with zero external software. MOBI, AZW3, and KFX files are validated and copied natively. DRM-protected books are not supported.

Your source files are read-only. The Kindle connection stays open across the batch. **Stop after this book** finishes the current conversion/copy safely and leaves the rest queued. Closing during work also waits for the current book. Removing an item from the list does not delete its source, generated output, or Kindle copy.

The app follows your OS appearance by default. Click the theme icon at the bottom of the sidebar (or use **View → Appearance → Light / Dark / System** in the macOS menu bar) to switch themes. The choice is remembered across launches, and the title bar matches the app.

## Requirements

- **No external software required.** Comics, EPUB → reflowable KFX, MOBI/AZW3/KFX, and Kindle USB MTP transfers all run 100% standalone in pure Rust (no Python, no Calibre, no Kindle Previewer, no plugins).
- **Windows:** Uses the built-in Windows Portable Devices (WPD) API via `mtp-rs` — no Zadig/WinUSB driver swap needed. Close File Explorer windows or Calibre accessing the Kindle before connecting.
- **Linux:** Uses `nusb` USB MTP directly. Install the included udev rule so your user can access Kindle USB without root, and unmount any desktop auto-mount (`gvfs-mtp`) or close Calibre before connecting:
  ```sh
  sudo cp assets/linux/99-kindle-thing.rules /etc/udev/rules.d/
  sudo udevadm control --reload-rules && sudo udevadm trigger
  ```
- **macOS:** Close Calibre or other MTP file managers before connecting. Local macOS bundles are ad-hoc signed rather than notarized.

## Build and package

Install a current stable Rust toolchain (`1.90+`):

- **macOS:** Xcode (`xcode-select`), for Metal shaders and icon compilation.
  ```sh
  cargo test --locked
  ./scripts/bundle.sh                                # host arch -> dist/Kindle Thing.app
  ./scripts/bundle.sh --target x86_64-apple-darwin --zip
  ./scripts/bundle.sh --target aarch64-apple-darwin --zip
  ```
- **Linux (AppImage):** `pkg-config`, `libfontconfig1-dev`, `libfreetype-dev`, `libxkbcommon-dev`, `libxkbcommon-x11-dev`, `libxcb1-dev`, `libxcb-shape0-dev`, `libxcb-xfixes0-dev`, `libxcb-render0-dev`, `libx11-dev`, `libwayland-dev`, `libvulkan-dev`, `desktop-file-utils`, `file`.
  ```sh
  cargo test --locked
  ./scripts/package-linux.sh                         # -> dist/Kindle-Thing-linux-<arch>.AppImage
  ```
- **Windows:** Visual Studio Build Tools (MSVC + Windows 10/11 SDK with `fxc.exe`) and Python 3 (for embedding `assets/AppIcon.ico`).
  ```powershell
  cargo test --locked
  pwsh -File scripts/package-windows.ps1             # -> dist/Kindle-Thing-windows-<arch>.zip
  ```

Optional command-line arguments import source paths, for example:

```sh
cargo run -- /path/to/comic-folder /path/to/book.epub
```

Environment overrides:

- `KINDLE_THING_DATA`: application data directory, useful for isolated test queues.

The default data directory follows your OS convention via `directories::ProjectDirs`:
- **macOS:** `~/Library/Application Support/com.kindlething.KindleThing`
- **Linux:** `~/.local/share/kindlething` (or `$XDG_DATA_HOME/kindlething`)
- **Windows:** `%LOCALAPPDATA%\kindlething\KindleThing\data`

It contains `queue.json`, `appearance.json`, `engine.log`, and a `books/<id>/` directory per import, including `book.kfx` (or native `.azw3`/`.mobi`), a cover thumbnail, a conversion manifest, and the transfer receipt. Converted files remain available after restarting. The **Output folder** button opens this location.

## Transfer and recovery

Copies go into `documents/Kindle Thing/` on the device over pure-Rust USB MTP (`mtp-rs` via WPD on Windows and `nusb` on macOS/Linux). Filenames include a content hash derived from the KFX payload. After upload, the file's presence and exact byte length are verified over MTP. An existing file matching both name and byte length is reused; a different-sized file is never overwritten.

A disconnected device or size mismatch leaves the book incomplete and clears the stale connection so it can be retried. If a partial or conflicting file already occupies the exact destination name, copying stops rather than replacing it; remove that specific file using your normal Kindle file manager before retrying. Previously verified copies and unrelated books are left alone.

Interrupted queue items become **Needs attention** after restart. Unreadable queue data is preserved in a backup before a fresh queue is started. One app instance owns a queue at a time. Source metadata changes (`path`, `size`, `mtime`) and damaged cached output invalidate the conversion cache automatically.

## Implementation and verification

Everything runs in-process in pure Rust:

- `src/app*` — GPUI window, metadata editing, queue, batch controls, live progress, and theme persistence
- `src/platform.rs` — cross-platform file-manager reveal/open, Windows verbatim path cleanup, portable atomic file replacement, and OS keybindings/USB hints
- `src/engine/images.rs` — natural ordering, symlink boundary checks, fast metadata fingerprinting, EXIF orientation, tint-aware B&W detection, true-black auto-leveling, parallel adaptive grayscale/color JPEG compression, and PSNR quality guard
- `src/engine/ion.rs` — Amazon Ion 1.0 binary encoder/decoder and KFX symbol tables
- `src/engine/kfx.rs` — KFX (`CONT` v2) container codec and fixed-layout comic KFX writer
- `src/engine/epub_kfx.rs` — standalone pure-Rust EPUB 2/3 → reflowable KFX compiler (HTML5/CSS, inline style events, anchors/links, nested lists, native tables, TOC/headings, RTL/Japanese vertical layout, image normalization)
- `src/engine/books.rs` — EPUB/MOBI/AZW3/KFX metadata & cover inspection, DRM rejection, and manifest caching
- `src/engine/device.rs` — pure-Rust USB MTP transfer (`mtp-rs` via WPD on Windows and `nusb` on macOS/Linux) with live throughput reporting and MTP size verification

The Rust test suite covers Ion binary encoding/decoding, natural order, hidden files, symlink boundaries, unchanged sources, smart B&W true-black leveling and color-accent/night-scene preservation, exact JPEG retention, both reading directions, page-order rejection, cache reuse/repair, source changes during conversion, failed images, EPUB inspection and standalone reflowable KFX compilation (including nested lists, native tables, mixed `<div>` blocks, emoji offsets, and Japanese RTL), MOBI inspection/DRM rejection, monotonic progress reporting, duplicate transfers, overwrite prevention, remote size mismatch handling, and session cleanup.

See [docs/DESIGN.md](docs/DESIGN.md) for the implementation boundaries.

## Dependencies and format references

The interface uses [GPUI Kit](https://github.com/longbridge/gpui-kit) and its bundled Lucide icons. USB MTP uses [mtp-rs](https://crates.io/crates/mtp-rs) on `nusb`. HTML/XML parsing uses `html5ever` and `roxmltree`. No external runtime or vendor tools are required.
