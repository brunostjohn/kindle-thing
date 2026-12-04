# Kindle Thing

A standalone native Rust / GPUI macOS app with a shadcn-style interface for getting comic folders and ordinary books onto a Kindle Scribe.

Open **`dist/Kindle Thing.app`**. The app runs locally; book contents are not uploaded anywhere.

## Use it

1. Drop a folder of comic pages or EPUB/MOBI/AZW3/KFX files into the window. The **Comic folder** and **Book files** buttons open native file pickers too.
2. Select a book to adjust its title and author. Comic folders default to right-to-left reading; choose left-to-right for western comics.
3. Choose **Convert only** to prepare books offline, or **Convert & copy** with your Scribe connected by USB.
4. Wait for **Verified on Kindle**, then click **Eject Kindle** before unplugging.

Each selected comic folder becomes one book. Nested folders are included in natural filename order (`1`, `2`, `10`); the first image is the cover. Put the cover first, and use sortable chapter/page names. This app does not infer volume boundaries or fetch missing chapters and covers. JPG, JPEG, PNG and WebP are supported; extract archives before importing.

Smart compression detects B&W pages even with mild paper tint, gently levels washed-out ink to true `#000000` black and off-white paper to `#FFFFFF` white (skipping dark/moody scenes), and encodes them as compact 1-channel opaque grayscale JPEGs with adaptive quality (PSNR ≥ 34.5 dB). Pages with color artwork or small color accents (such as colored SFX) stay full RGB color. Dimensions and double-page spreads are preserved, and already-smaller clean JPEGs are never enlarged. Turn compression off to retain original JPEG bytes when no orientation correction is needed. PNG/WebP and rotated images are normalized to opaque JPEG.

Ordinary EPUB books are compiled locally to reflowable KFX in pure Rust (supporting EPUB 2 & 3, metadata, covers, CSS styles, headings, inline formatting, links, anchors, nested lists, native tables, RTL/Japanese vertical text, and images) with zero external software. MOBI, AZW3, and KFX files are validated and copied natively. DRM-protected books are not supported.

Your source files are read-only. The Kindle connection stays open across the batch. **Stop after this book** finishes the current conversion/copy safely and leaves the rest queued. Closing during work also waits for the current book. Removing an item from the list does not delete its source, generated output, or Kindle copy.

The app follows macOS appearance by default. Use **View → Appearance → Light / Dark / System** in the menu bar to choose a theme. The choice is remembered across launches, and the title bar matches the app.

## Requirements

- **No external software required.** Comics, EPUB → reflowable KFX, MOBI/AZW3/KFX, and Kindle USB MTP transfers all run 100% standalone in pure Rust (no Python, no Calibre, no Kindle Previewer, no plugins).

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

- `KINDLE_THING_DATA`: application data directory, useful for isolated test queues.

The default data directory is `~/Library/Application Support/com.kindlething.KindleThing`. It contains `queue.json`, `appearance.json`, `engine.log`, and a `books/<id>/` directory per import, including `book.kfx` (or native `.azw3`/`.mobi`), a source/conversion manifest, optional per-book conversion log, prepared pages, and the verified transfer receipt. Converted files remain available after restarting. The **Output folder** button reveals this location.

## Transfer and recovery

Copies go into `documents/Kindle Thing/` on the device over pure-Rust USB MTP (`mtp-rs` / `nusb`). Filenames include a content hash. Every transfer is read back over USB and verified against the local SHA-256 and byte length. An identical existing copy is checked and reused. Different existing files are never overwritten.

A disconnected device or failed readback leaves the book incomplete and clears the stale connection so it can be retried. If a corrupt file already occupies the exact destination name, copying stops rather than replacing it; remove that specific failed copy using your normal Kindle file manager before retrying. Previously verified copies and unrelated books are left alone.

Interrupted queue items become **Needs attention** after restart. Unreadable queue data is preserved in a backup before a fresh queue is started. One app instance owns a queue at a time. Source changes and damaged cached output invalidate the conversion cache.

## Implementation and verification

Everything runs in-process in pure Rust:

- `src/app*` — GPUI window, metadata editing, queue, batch controls, and theme persistence
- `src/engine/images.rs` — natural ordering, symlink boundary checks, EXIF orientation, tint-aware B&W detection, true-black auto-leveling, adaptive grayscale/color JPEG compression, and PSNR quality guard
- `src/engine/ion.rs` — Amazon Ion 1.0 binary encoder/decoder and KFX symbol tables
- `src/engine/kfx.rs` — KFX (`CONT` v2) container codec and fixed-layout comic KFX writer/validator
- `src/engine/epub_kfx.rs` — standalone pure-Rust EPUB 2/3 → reflowable KFX compiler (HTML5/CSS, inline style events, anchors/links, nested lists, native tables, TOC/headings, RTL/Japanese vertical layout, image normalization)
- `src/engine/books.rs` — EPUB/MOBI/AZW3/KFX metadata & cover inspection, DRM rejection, and manifest caching
- `src/engine/device.rs` — pure-Rust USB MTP transfer (`mtp-rs` on `nusb`) with streaming SHA-256 readback verification

The Rust test suite covers Ion binary encoding/decoding, natural order, hidden files, symlink boundaries, unchanged sources, smart B&W true-black leveling and color-accent/night-scene preservation, exact JPEG retention, both reading directions, page-order rejection, cache reuse/repair, source changes during conversion, failed images, EPUB inspection and standalone reflowable KFX compilation (including nested lists, native tables, mixed `<div>` blocks, emoji offsets, and Japanese RTL), MOBI inspection/DRM rejection, duplicate transfers, overwrite prevention, corrupt readback, and session cleanup.

See [docs/DESIGN.md](docs/DESIGN.md) for the implementation boundaries.

## Dependencies and format references

The interface uses [GPUI Kit](https://github.com/longbridge/gpui-kit) and its bundled Lucide icons. USB MTP uses [mtp-rs](https://crates.io/crates/mtp-rs) on `nusb`. HTML/XML parsing uses `html5ever` and `roxmltree`. No external runtime or vendor tools are required.
