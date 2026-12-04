# Kindle Thing

A standalone native Rust / GPUI macOS app with a shadcn-style interface for getting comic folders and ordinary books onto a Kindle Scribe.

Open **`dist/Kindle Thing.app`**. The app runs locally; book contents are not uploaded anywhere.

## Use it

1. Drop a folder of comic pages or EPUB/MOBI/AZW3/KFX files into the window. The **Comic folder** and **Book files** buttons open native file pickers too.
2. Select a book to adjust its title and author. Comic folders default to right-to-left reading; choose left-to-right for western comics.
3. Choose **Convert only** to prepare books offline, or **Convert & copy** with your Scribe connected by USB.
4. Wait for **Verified on Kindle**, then click **Eject Kindle** before unplugging.

Each selected comic folder becomes one book. Nested folders are included in natural filename order (`1`, `2`, `10`); the first image is the cover. Put the cover first, and use sortable chapter/page names. This app does not infer volume boundaries or fetch missing chapters and covers. JPG, JPEG, PNG and WebP are supported; extract archives before importing.

Smart compression keeps color pages in color, preserves dimensions and double-page spreads, and never enlarges an already smaller ordinary JPEG. Turn it off to retain original JPEG bytes when no orientation correction is needed. PNG/WebP and rotated images are normalized to JPEG. Compression is lossy and has a quality guard; it does not crop, resize, split spreads, or apply gamma changes.

Ordinary EPUB books are converted to reflowable KFX with their metadata and covers (requires Amazon Kindle Previewer). MOBI, AZW3, and KFX files are validated and copied natively with no external software. DRM-protected books are not supported.

Your source files are read-only. The Kindle connection stays open across the batch. **Stop after this book** finishes the current conversion/copy safely and leaves the rest queued. Closing during work also waits for the current book. Removing an item from the list does not delete its source, generated output, or Kindle copy.

The app follows macOS appearance by default. Use **View → Appearance → Light / Dark / System** in the menu bar to choose a theme. The choice is remembered across launches, and the title bar matches the app.

## Requirements

- **Comics, MOBI/AZW3/KFX, and Kindle USB MTP transfer:** **No external software required.** Everything runs standalone in pure Rust (no Python, no Calibre, no plugins).
- **EPUB → reflowable KFX conversion (optional):** [Amazon Kindle Previewer](https://www.amazon.com/Kindle-Previewer/b?node=21381691011) (Kindle Previewer 3 or 4). On Apple Silicon Macs, Kindle Previewer 3 requires Rosetta 2.

Close Calibre or other MTP file managers before connecting the Scribe so the USB MTP session isn't locked.

This is a local macOS build, ad-hoc signed rather than notarized. The included bundle targets the build Mac's architecture.

## Build and check

Install a current stable Rust toolchain (1.90+) and Xcode (selected with `xcode-select`; `gpui-kit` compiles Metal shaders via `xcrun metal`, and `./scripts/bundle.sh` uses Xcode 26+ `actool` for `assets/AppIcon.icon`, falling back to `assets/AppIcon.icns` on older Xcode).

```sh
cargo run
cargo test
./scripts/bundle.sh
```

The bundle is written to `dist/Kindle Thing.app`. Its layered icon is authored in `assets/AppIcon.icon` using Apple Icon Composer, with editable SVG artwork in `assets/icon-layers/`. Use `./scripts/bundle.sh --debug` for a faster development bundle. Optional command-line arguments import source paths, for example:

```sh
cargo run -- /path/to/comic-folder /path/to/book.epub
```

Environment overrides:

- `KINDLE_THING_PREVIEWER`: full path to Kindle Previewer `.app` or CLI binary.
- `KINDLE_THING_DATA`: application data directory, useful for isolated test queues.

The default data directory is `~/Library/Application Support/com.kindlething.KindleThing`. It contains `queue.json`, `appearance.json`, `engine.log`, and a `books/<id>/` directory per import, including `book.kfx` (or native `.azw3`/`.mobi`), a source/conversion manifest, optional per-book conversion log, prepared pages, and the verified transfer receipt. Converted files remain available after restarting. The **Output folder** button reveals this location.

## Transfer and recovery

Copies go into `documents/Kindle Thing/` on the device over pure-Rust USB MTP (`mtp-rs` / `nusb`). Filenames include a content hash. Every transfer is read back over USB and verified against the local SHA-256 and byte length. An identical existing copy is checked and reused. Different existing files are never overwritten.

A disconnected device or failed readback leaves the book incomplete and clears the stale connection so it can be retried. If a corrupt file already occupies the exact destination name, copying stops rather than replacing it; remove that specific failed copy using your normal Kindle file manager before retrying. Previously verified copies and unrelated books are left alone.

Interrupted queue items become **Needs attention** after restart. Unreadable queue data is preserved in a backup before a fresh queue is started. One app instance owns a queue at a time. Source changes and damaged cached output invalidate the conversion cache.

## Implementation and verification

Everything runs in-process in pure Rust:

- `src/app*` — GPUI window, metadata editing, queue, batch controls, and theme persistence
- `src/engine/images.rs` — natural ordering, symlink boundary checks, EXIF orientation, grayscale detection, smart JPEG compression, and PSNR quality guard
- `src/engine/ion.rs` — Amazon Ion 1.0 binary encoder/decoder and KFX symbol tables
- `src/engine/kfx.rs` — KFX (`CONT` v2) container codec, fixed-layout comic KFX writer/validator, and KPF-to-KFX repackager
- `src/engine/books.rs` — EPUB/MOBI/AZW3/KFX metadata & cover inspection, caching, and optional Kindle Previewer CLI orchestration
- `src/engine/device.rs` — pure-Rust USB MTP transfer (`mtp-rs` on `nusb`) with streaming SHA-256 readback verification

The Rust test suite covers Ion binary encoding/decoding, natural order, hidden files, symlink boundaries, unchanged sources, compression, exact JPEG retention, both reading directions, page-order rejection, cache reuse/repair, source changes during conversion, failed images, EPUB inspection, duplicate transfers, overwrite prevention, corrupt readback, and session cleanup.

See [docs/DESIGN.md](docs/DESIGN.md) for the implementation boundaries.

## Dependencies and format references

The interface uses [GPUI Kit](https://github.com/longbridge/gpui-kit) and its bundled Lucide icons. USB MTP uses [mtp-rs](https://crates.io/crates/mtp-rs) on `nusb`. Amazon Kindle Previewer is optional separately installed vendor software used only for EPUB → KFX conversion.
