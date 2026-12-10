<!-- rumdl-disable MD033 MD041 -->
<a id="readme-top"></a>

<div align="center">
  <a href="https://github.com/brunostjohn/kindle-thing">
    <img src="assets/AppIcon.png" alt="Kindle Thing logo" width="96" height="96">
  </a>

  <h3 align="center">Kindle Thing</h3>

  <p align="center">
    Drag &amp; drop books, comics, and manga onto your Kindle.
    <br />
    Skip Calibre, KCC, and Kindle Previewer. Convert up to 400 pages/sec on your GPU with KFX files up to 50% smaller.
    <br />
    <br />
    <a href="https://github.com/brunostjohn/kindle-thing/releases"><strong>Download latest release »</strong></a>
    <br />
    <br />
    <a href="#about-the-project">About</a>
    &middot;
    <a href="#benchmarks">Benchmarks</a>
    &middot;
    <a href="#getting-started">Getting started</a>
    &middot;
    <a href="#cli--ai-agent-support">CLI &amp; Agents</a>
    &middot;
    <a href="#building">Building</a>
  </p>
</div>

<details>
  <summary>Table of Contents</summary>
  <ol>
    <li><a href="#about-the-project">About the project</a></li>
    <li><a href="#benchmarks">Benchmarks</a></li>
    <li><a href="#getting-started">Getting started</a></li>
    <li><a href="#cli--ai-agent-support">CLI &amp; AI agent support</a></li>
    <li><a href="#building">Building</a></li>
    <li><a href="#contributing">Contributing</a></li>
    <li><a href="#sponsors">Sponsors</a></li>
    <li><a href="#license">License</a></li>
    <li><a href="#contact">Contact</a></li>
    <li><a href="#acknowledgments">Acknowledgments</a></li>
  </ol>
</details>

## About the project

<p align="center">
  <img src="assets/screenshot-dark.png" alt="Kindle Thing desktop app" width="840">
</p>

Kindle Thing is a standalone native desktop app and CLI for macOS, Windows, and Linux (`aarch64` & `amd64`) built in Rust and GPUI. Everything runs locally on your machine with GPU acceleration (Metal, DirectX 12 / DirectML, Vulkan) and SIMD, with no Calibre, Kindle Previewer, KindleGen, Python, or cloud uploads.

### Books & documents

Every file is converted to the Kindle's native KFX format before it's copied, instead of relying on AZW3 or MOBI.

- **Amazon Store parity:** writes native `EBOK` KFX with full-color lockscreen covers, series grouping, real page numbers, and auto-generated tables of contents.
- **Offline X-Ray & Word Wise:** generates character indexes, key terms, and inline vocabulary hints locally without an Amazon account.
- **6 reading styles & custom CSS:** use the presets that come with the app (Publisher, Novel, Modern, Compact, Accessible, Technical) or write custom CSS, with a live preview of how it looks on your Kindle.
- **Smart PDF handling:** keep textbooks and papers pixel-exact as KFX Print Replica, or reflow prose PDFs cleanly for smaller screens.
- **16 formats & web articles:** drop `EPUB`, `PDF`, `DOCX`, `ODT`, `MD`, `HTML`, `RTF`, `TXT`, `FB2`, `TEX`, `ORG`, `ADOC`, `MOBI`, `AZW3`, `KFX`, or paste any article URL.

### Comics & manga

Combines Oklab color science, 2D frequency filtering, and local machine learning to produce sharp E-Ink output while running on your GPU at hundreds of pages per second.

- **Adaptive Oklab color & 300 PPI Kaleido edge pop:** lifts shadows and chroma for washed-out Colorsoft / Kaleido 3 screens while clamping warm hues so skin tones stay natural, and sharpens matching-luminance color boundaries on the underlying 300 PPI monochrome screen.
- **Full-color 4:4:4 covers & clean monochrome scans:** classifies every page individually so covers and color inserts stay full 4:4:4 color, while B&W pages snap gray paper backgrounds to pure white without losing fine hair strokes or halftone screentones.
- **2D FFT rainbow eraser:** strips diagonal halftone frequencies that trigger green and magenta moiré on Colorsoft's 150 PPI RGB grid while keeping ink crisp.
- **Guided View & Virtual Panels:** detects manga (RTL) and comic (LTR) panel gutters on GPU and embeds native KFX Guided View alongside Kindle Virtual Panels.
- **Local 2× AI upscaling:** bundles ONNX Waifu2x on CoreML and DirectML to remove JPEG blocks and sharpen low-resolution scans under 85% screen height.
- **Per-page compression & sharp zoom:** tests lossless 1-bit Atkinson, 4-bit E-Ink PNG, indexed color PNG, and MozJPEG encoders on every page and keeps the smallest crisp result, while splitting oversized spreads into zoom tiles so pinching in stays fast and sharp.
- **Page geometry & huge volumes:** joins matching half-pages into double-page spreads, straightens crooked scans, slices vertical webtoons along blank gutters, supports `CBZ`, `CBR`, `CB7`, `CBT`, and image folders, and auto-splits multi-GB volumes at Kindle's 2 GB KFX ceiling.

### Built-in tools & device management

- **Z-Library & online comic search:** search books (signed in or guest) and online comic series from one modal; chapters assemble into volumes automatically (including decimal specials like `125.5`) over a parallel download queue.
- **On-device USB & MTP manager:** passive zero-polling hotplug detection for MTP and USB Mass Storage Kindles (`nusb` on macOS/Linux, built-in WPD on Windows with no Zadig driver swap). Fix covers, metadata, and `PDOC` tags directly on your Kindle, or pull books to reprocess without losing `.sdr` highlights.
- **Calibre & merging:** browse Calibre libraries directly and merge chapters or volumes with an automatic TOC.
- **Highlights, Vocabulary Builder & fonts:** export deduplicated `My Clippings.txt` notes and `vocab.db` words to Markdown, JSON, Anki, or Readwise, and install custom `.ttf` / `.otf` reading fonts straight onto your Kindle.
- **Auto-updates:** checks GitHub Releases, verifies downloads against `SHA256SUMS.txt` (plus optional Minisign signatures), installs `.dmg` / `.msi` / `.AppImage` updates (including the bundled `kt` CLI, ONNX models, and installed AI agent skill) in the background, and automatically migrates legacy standalone Windows `.exe` installs into the per-user MSI installation.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Benchmarks

Measured against `KCC v13.0.4 --mozjpeg` across 5 real manga volumes (1,566 pages, 340.4 MB source CBZs: *Death Note Colored Vol. 1*, *Death Note Vols. 3–5*, and *Fullmetal Alchemist Vol. 1*) on an Apple M4 Max (16-core, Metal GPU). Full methodology and per-volume breakdowns live in [docs/benchmarks/manga_compression_comparison.md](docs/benchmarks/manga_compression_comparison.md).

| Target | KCC (`--mozjpeg`) | Kindle Thing (`Default`) | Kindle Thing (`Compact`) | v0.5 Avg Speed (35 runs) | Peak Burst |
| :--- | ---: | ---: | ---: | ---: | ---: |
| **All Colorsoft (Kaleido 3)** | 499.8 MB (15.2 p/s) | 300.6 MB (**−39.9%**) | 236.5 MB (**−52.7%**) | **329.4 p/s** (21.7×) | **407.8 p/s** |
| **Paperwhite 12 + Colorsoft** | 442.7 MB (16.4 p/s) | 342.9 MB (**−22.5%**) | 273.3 MB (**−38.3%**) | **329.4 p/s** (20.1×) | **407.8 p/s** |

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Getting started

Grab a prebuilt installer from [Releases](https://github.com/brunostjohn/kindle-thing/releases) (macOS `.dmg`, Windows `.msi`, and Linux `.AppImage` for `aarch64` & `amd64`), or build from source below.

1. Drop books, comics, manga archives, folders, or web URLs into the window, or use **Search**, **Sources**, or **Add files or folders**.
2. Click any item to customize metadata, reading presets, PDF mode (`Print Replica` / `Reflow`), or comic overrides, or open **Settings** to pick your compression profile (`Default`, `Crisp`, `Compact`), upscaling, panel navigation, and Kindle model.
3. Click **Convert only** to prepare KFX files offline, or **Convert & copy** with your Kindle plugged in over USB.
4. Click **Eject** before unplugging.

Platform USB notes:

- **macOS:** close Calibre or other MTP file managers before connecting. Prebuilt bundles are ad-hoc signed rather than notarized.
- **Windows:** uses built-in WPD; close File Explorer windows or Calibre accessing the Kindle before connecting.
- **Linux:** install the included udev rule and unmount `gvfs-mtp` (or close Calibre) before connecting:

  ```sh
  sudo cp assets/linux/99-kindle-thing.rules /etc/udev/rules.d/
  sudo udevadm control --reload-rules && sudo udevadm trigger
  ```

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## CLI & AI agent support

Kindle Thing bundles its headless, GPU/SIMD-accelerated CLI (`kt`, crate `crates/kt-cli`, zero GUI dependencies) directly inside every macOS `.dmg`, Windows `.msi` (automatically added to `PATH`), and Linux `.AppImage` release:

```sh
kt book convert ./vol-04.cbz --send --json --progress ndjson
```

- **Global AI agent skill installer:** open **Settings → CLI & AI agents → Install skill** (or run `kt config install-skill`) to install the `kindle-thing-cli` skill globally into `~/.agents/skills/` and `~/.claude/skills/`.
- **Dual-mode output contract:** `stdout` emits clean human tables on a TTY and a single structured JSON envelope (`--json` or auto-detected when piped, with `--ndjson` and `--fields` projection). `stderr` streams live animated progress bars on a TTY or throttled **NDJSON progress events** (`start`, `item_start`, `progress` with `pct`/`rate`/`eta_ms`, `item_done`, `done`) when piped or passed `--progress ndjson`.
- **Full end-to-end capabilities:** `kt book` (`inspect`, `convert`, `merge`, `split`, `fetch-url`), `kt device` (`status`, `books`, `send`, `delete`, `meta`, `auto-group`, `pull`, `clippings`, `vocab`, `backup`, `fonts`, `eject`), `kt online` (`search`, `comic-info`, `download`, `auth`), `kt calibre`, `kt metadata`, `kt config` (`doctor`, `set`, `show`, `install-skill`), `kt models`, plus runtime self-description via `kt schema --json` and `kt guide`.
- **Docs & Agent Skill:** See [docs/CLI.md](docs/CLI.md) for the full reference and [skills/kindle-thing-cli/SKILL.md](skills/kindle-thing-cli/SKILL.md) for the ready-to-use Agent Skill.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Building

`cargo run` should cut it (with a stable Rust `1.90+` toolchain). To build just the headless CLI without GPUI:

```sh
cargo build --release -p kt-cli
```

Dependencies by platform:

- **macOS**
  - Xcode (`xcode-select`, for Metal shaders)
- **Linux**
  - `pkg-config`
  - `libfontconfig1-dev`
  - `libfreetype-dev`
  - `libxkbcommon-dev`
  - `libxkbcommon-x11-dev`
  - `libxcb1-dev`
  - `libxcb-shape0-dev`
  - `libxcb-xfixes0-dev`
  - `libxcb-render0-dev`
  - `libx11-dev`
  - `libwayland-dev`
  - `libvulkan-dev`
- **Windows**
  - Visual Studio Build Tools (MSVC)
  - Windows 10/11 SDK (with `fxc.exe`)

### UI testing & dev options

- **Fake UI mode** (isolated temp sandbox with seeded books & simulated USB/transfers; compiled out of default builds):

  ```sh
  cargo run --features fake-ui
  ```

- **Import via CLI:**

  ```sh
  cargo run -- /path/to/comic.cbz /path/to/book.epub
  ```

- **Data directory override:** set `KINDLE_THING_DATA` to isolate `queue.json`, `settings.json`, `engine.log`, and `books/`.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Contributing

Pull requests are accepted, but straight slop won't be merged. Before opening a PR, verify both default and `fake-ui` targets pass cleanly with zero warnings:

```sh
cargo test --locked --workspace
cargo test --locked --workspace --features fake-ui
```

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Sponsors

Thank you for your ongoing support. [Click here to become my sponsor.](https://github.com/sponsors/brunostjohn)

<!-- sponsors --><!-- sponsors -->

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## License

Licensed under GPL-3.0-only (see [LICENSE](LICENSE)).

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Contact

Bruno St John: [@brunostjohn](https://x.com/brunostjohn) on Twitter.

Project link: [github.com/brunostjohn/kindle-thing](https://github.com/brunostjohn/kindle-thing)

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Acknowledgments

Thanks to these projects and crates:

- [GPUI](https://www.gpui.rs), [GPUI Kit](https://github.com/longbridge/gpui-kit), and [gpui-updater](https://github.com/AprilNEA/gpui-updater)
- [Kindle Comic Converter (KCC)](https://github.com/ciromattia/kcc) for inspiration on comic processing, Kaleido 3 rainbow artifact suppression, margin cropping, spread handling, and webtoon slicing
- [wgpu](https://wgpu.rs), [ort](https://ort.pyke.io), [pic-scale](https://crates.io/crates/pic-scale), and [zune-jpeg](https://crates.io/crates/zune-jpeg)
- [mtp-rs](https://crates.io/crates/mtp-rs) and [nusb](https://crates.io/crates/nusb)
- [hayro](https://crates.io/crates/hayro), [image](https://crates.io/crates/image), and [jpeg-encoder](https://crates.io/crates/jpeg-encoder)
- [html5ever](https://crates.io/crates/html5ever), [roxmltree](https://crates.io/crates/roxmltree), and [zip](https://crates.io/crates/zip)

<p align="right">(<a href="#readme-top">back to top</a>)</p>

---

Amazon, Kindle, Kindle Scribe, and Kindle Colorsoft are trademarks of Amazon.com, Inc. or its affiliates. This project claims no ownership of them and intends no infringement.
