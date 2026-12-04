# Validation — 2026-10-26

The macOS Apple Silicon build was exercised with original test material. These checks did not modify the earlier transferred book library.

| Check | Result |
| --- | --- |
| `cargo test` | Passed: interrupted queue recovery and retained completion state |
| Calibre `tests/test_engine.py` | Passed: 15 image, KFX, cache, source-integrity and simulated MTP regression tests |
| `cargo build --release` | Passed: optimized arm64 binary |
| Release app bundle | Passed: ad-hoc signature verification, property-list validation, matching build UUID; approximately 19 MB |
| Native comic-folder picker and metadata editing | Passed, including author and left-to-right direction |
| Native EPUB and MOBI pickers | Passed: metadata and cover loaded |
| Comic conversion through the app | Passed: 3 pages, 527,579-byte KFX, 0.30 seconds |
| EPUB conversion through the app | Passed: 293,397-byte KFX, 17.10 seconds |
| MOBI conversion through the app | Passed: 294,005-byte KFX, 16.68 seconds |
| Generated output hashes and unchanged source manifests | Passed for all three GUI conversions |
| Layout at 1240 × 800 and minimum 980 × 640 content sizes | Visually checked, including independently scrolling book details |
| Removing test imports | Passed: queue cleared; source and generated files retained |
| Connect without a Scribe | Correctly showed the USB-cable recovery message |

The regression suite validates both reading directions, exact embedded page order and dimensions, color/gray preparation, byte-exact original JPEG mode, natural filename ordering, hidden files, external symlink rejection, source additions during conversion, cache reuse, damaged output/manifest repair, unreadable images, duplicate transfer detection, overwrite refusal, corrupt readback rejection, and persistent session/cleanup behavior. MTP regression tests use a fake device and do not prove current hardware behavior.

The Scribe was unplugged during this app's validation. A new real-device transfer and on-device rendering check remain unverified. The app uses the same installed Calibre MTP driver as the earlier successful transfer, but its direct comic KFX writer is new and still needs that device check. Finder drag-and-drop is wired to GPUI's `ExternalPaths` handler; the native file-picker route was exercised. Stop-after-current behavior and forced-process termination were inspected in code, not exercised against an active hardware transfer.

Rust reports an upstream future-compatibility warning for `block 0.1.6`; the current toolchain builds and tests successfully. KFX decoding reports unknown-generator warnings for the honest `Kindle Thing` creator tag. Structural errors are rejected separately.

Raw development logs are in the ignored `tests/work/` directory. GUI conversion manifests and outputs are retained in the app's application-data directory. No CI or notarization pipeline is configured for this local project.

## Appearance and icon polish — 2026-11-04

- `cargo test --locked`: all four Rust tests passed, including appearance resolution,
  separate preference persistence, contrast checks for both palettes, and queue recovery.
- `./scripts/bundle.sh`: release build and Icon Composer asset compilation passed.
  `codesign --verify --deep --strict` and bundle property-list validation passed.
- Native GUI: verified Light and Dark from View → Appearance, immediate repaint,
  matching title-bar backgrounds, left-aligned sidebar labels/icons, 12-point gaps
  between icons and labels, 8-point gaps between rows, and right-aligned counts.
- Verified completed-book list and wrapped long title in details. Dark preference
  survived a quit and relaunch. The live system-theme change path is covered by
  resolution tests; changing the Mac's global appearance was not part of this check.
- Opened the three-layer `.icon` document in Apple Icon Composer and visually
  reviewed its final charcoal, ivory, and amber composition. The release contains
  the compiled `Assets.car` and `AppIcon.icns`.
- The existing two-book queue was byte-for-byte unchanged across validation.
  No conversion or device transfer was performed in this appearance-only pass.

The Python engine was unchanged; its regression suite was not rerun for this pass.
There is no configured CI for this standalone local project.

## Standalone pure-Rust engine — 2026-12-04

- Replaced the Python/Calibre/KFX-Output subprocess engine with an in-process pure-Rust engine:
  - `src/engine/ion.rs` (Amazon Ion 1.0 binary codec & KFX symbol tables)
  - `src/engine/kfx.rs` (KFX `CONT` v2 container reader/writer, fixed-layout comic KFX writer/validator, KPF-to-KFX repackager)
  - `src/engine/images.rs` (natural ordering, symlink boundary checks, EXIF orientation, grayscale detection, smart JPEG compression with 33 dB PSNR guard)
  - `src/engine/books.rs` (pure-Rust EPUB/MOBI/AZW3/KFX inspection, manifest caching, optional Amazon Kindle Previewer 3/4 CLI orchestration)
  - `src/engine/device.rs` (pure-Rust USB MTP transfer via `mtp-rs` / `nusb` with SHA-256 readback verification)
- `cargo test --locked`: all 16 Rust tests passed (appearance, queue recovery, Ion binary round-trip & reference container decode, natural ordering, symlink boundary, smart compression & byte-exact JPEG retention, comic KFX round-trip both directions & page-order rejection, cache reuse/repair/source-change/broken-page handling, EPUB inspection, MOBI inspection/DRM rejection, EPUB → Kindle Previewer → KPF → KFX conversion, and simulated MTP session/dedupe/overwrite/readback/disconnect checks).
- Cross-checked both pure-Rust comic KFX and pure-Rust EPUB KFX outputs against the independent `YJ_Book.decode_book()` reference decoder: zero structural errors, verified metadata (`title`, `author`, `PDOC`), reading order, and embedded covers.
- `./scripts/bundle.sh`: release build, `codesign --verify --deep --strict`, `otool -L` (only macOS system frameworks, zero third-party dylibs), and `--remap-path-prefix` check (zero local home-path strings in release binary) all passed.
- Real-hardware MTP transfer against a plugged-in Kindle Scribe remains to be exercised on device.

## Pure-Rust EPUB→KFX compiler & smart true-black B&W comics — 2026-12-04

- Added standalone pure-Rust EPUB 2/3 → reflowable KFX compiler (`src/engine/epub_kfx.rs`) and removed all Kindle Previewer CLI / KPF SQLite (`rusqlite`) / `png` code and dependencies.
- Upgraded comic image preparation (`src/engine/images.rs`) with paper-tint-aware B&W detection, gentle true-black (`#000000`) / pure-white (`#FFFFFF`) auto-leveling with dark-scene protection, and adaptive grayscale JPEG compression (`58..=84`, PSNR ≥ 34.5 dB, opaque `$285` format) while preserving color artwork and small color SFX accents in full RGB.
- Cross-checked 4 adversarial stress-test EPUBs (EPUB 3 complex novel with CSS/unicode/inline spans/footnotes/links/lists/HR/PNG/GIF/WebP, EPUB 2 legacy with NCX/SVG cover/native table/`<pre>`, Japanese RTL vertical with BOM/emoji offsets/nested `<ul>`/table/empty anchor/missing `<img>`, and messy mixed bare-text + `<p>` inside `<div>`) against official Amazon Kindle Previewer 3 (`YJ_Book` deep diff):
  - `0` structural `reported_errors` and `0` `YJ_Book` warnings across all 4 EPUBs and an 8-page mixed-chaos stress-test comic.
  - Exact 100% parity on metadata, sections, headings, TOC, links, anchors, nested list counts, native `$278` table AST, `$142` style-event `(offset, len, style, link)` tuples (including 4-byte emoji scalar offsets and full-block inline style promotion), Japanese vertical-RL `$538`/`$585` markers, and opaque `$285` image normalization.
  - Note: random container/asset IDs (`CR!...`), random book GUIDs, generated internal symbol names, and image encoder quantizer bytes naturally differ even across consecutive official Kindle Previewer runs; structural and semantic output matches official KFX.
- `cargo test --locked`: 20/20 Rust tests passed with 0 compiler warnings.
- `./scripts/bundle.sh`: release build, `codesign --verify --deep --strict`, `otool -L` (macOS system frameworks only), and `strings` home-path check all passed.
- Real-hardware USB MTP transfer and on-device Kindle Scribe rendering remain to be tested with a physical cable.

## Cross-platform matrix (macOS / Windows / Linux × aarch64 / amd64) — 2026-12-04

- Added `src/platform.rs` for cross-platform file-manager open/reveal (`open`, `explorer.exe /select`, `xdg-open`), Windows verbatim `\\?\` path cleanup, forward-slash relative path normalization, portable atomic file replacement, OS keybindings (`cmd-q`/`cmd-o` on macOS, `ctrl-q`/`ctrl-o` on Windows/Linux), and OS-specific USB troubleshooting hints.
- Added `#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]` in `src/main.rs`, Linux `TitleBar::on_close_window` guard + in-app sidebar appearance switcher (`System` / `Light` / `Dark`) in `src/app/ui.rs`, and dynamic Amazon `0x1949` non-mass-storage VID/PID discovery in `src/engine/device.rs` so `mtp-rs` matches MTP Kindles through Windows WPD without WinUSB driver swaps.
- Generated multi-resolution `assets/AppIcon.ico` (6 sizes, 16–256 px) + Win32 `UpdateResourceW` icon embedder (`scripts/embed-win-icon.py`), Linux `.desktop` / AppStream metainfo / `99-kindle-thing.rules` udev rules, platform packaging scripts (`scripts/bundle.sh`, `scripts/package-linux.sh` for AppImage, `scripts/package-windows.ps1`), and 6-target GitHub Actions workflows (`.github/workflows/ci.yml`, `.github/workflows/release.yml`).
- Verified locally on Apple Silicon macOS:
  - `cargo test --locked`: 23/23 tests passed, 0 compiler warnings.
  - `./scripts/bundle.sh --target x86_64-apple-darwin --zip`: built `Kindle-Thing-macos-amd64.zip` (`Mach-O 64-bit executable x86_64`, `codesign --verify --deep --strict` passed, 0 local path leaks).
  - `./scripts/bundle.sh --target aarch64-apple-darwin --zip`: built `Kindle-Thing-macos-aarch64.zip` (`Mach-O 64-bit executable arm64`, `codesign --verify --deep --strict` passed, 0 local path leaks).
  - Validated YAML syntax of `.github/workflows/{ci,release}.yml`, shell syntax of `scripts/{bundle,package-linux}.sh`, and ICO parsing in `scripts/embed-win-icon.py`.
- Windows (`amd64` / `aarch64`) and Linux AppImage (`amd64` / `aarch64`) native builds and tests are wired into GitHub Actions runners (`windows-latest`, `windows-11-arm`, `ubuntu-24.04`, `ubuntu-24.04-arm`) and have not yet been executed on live Windows/Linux hosts from this macOS workstation.
