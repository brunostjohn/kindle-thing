<!-- rumdl-disable MD033 MD041 -->
<a id="readme-top"></a>

<div align="center">
  <a href="https://github.com/brunostjohn/kindle-thing">
    <img src="assets/AppIcon.png" alt="Kindle Thing logo" width="96" height="96">
  </a>

  <h3 align="center">Kindle Thing</h3>

  <p align="center">
    A standalone native Rust desktop app for getting comics, manga, and books onto a Kindle.
    <br />
    <a href="#getting-started"><strong>Getting started »</strong></a>
    <br />
    <br />
    <a href="#about-the-project">About</a>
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
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshot-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshot-light.png">
    <img src="assets/screenshot-dark.png" alt="Kindle Thing desktop app" width="840">
  </picture>
</p>

Kindle Thing is a fast, standalone native desktop app (macOS, Windows, and Linux on `aarch64` & `amd64`) built in pure Rust and GPUI. Everything runs locally in-process, with no Calibre, Kindle Previewer, KindleGen, Python, or cloud uploads.

- **Comics & manga (folders or `.cbz`)** compile directly to fixed-layout KFX (`CONT` v2) with colorful covers, automatic manga (RTL) vs western comic / manhwa (LTR) reading-direction detection (`ComicInfo.xml`, naming/script cues, and interior page sampling), and an automatic Kindle chapter Table of Contents from nested subfolders.
- **Smart image pipeline:** tint-aware B&W detection with true-black / pure-white auto-leveling (preserving color pages and small colored accents), adaptive baseline JPEG compression (PSNR ≥ 34.5 dB), outer margin cropping, vertical webtoon strip slicing at horizontal gutters, Kaleido 3 / Colorsoft 2D FFT rainbow moiré suppression, and configurable double-page spreads (`Keep` / `Split` / `Rotate`).
- **Books (`.epub`, `.mobi`, `.azw3`, `.kfx`):** pure-Rust EPUB 2 & 3 → reflowable KFX compiler (styles, covers, TOC, links, nested lists, tables, RTL/Japanese vertical text, and images) plus native passthrough for DRM-free MOBI, AZW3, and KFX files.
- **Direct USB MTP transfer:** passive zero-polling Kindle USB hotplug auto-detection and direct transfers via `mtp-rs` (`nusb` on macOS/Linux, built-in WPD on Windows with no Zadig driver swap).
- **Auto-updates:** automatically checks GitHub Releases, verifies downloads against `SHA256SUMS.txt` (plus optional Minisign signatures), installs `.dmg` / `.msi` / `.AppImage` updates (including bundled ONNX upscaling models and runtime libraries) in the background, and shows a **Restart to update** button once ready (deferring cleanly to package managers when managed externally). Existing standalone Windows `.exe` installs automatically migrate into the per-user MSI installation on update.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Getting started

Grab a prebuilt binary from [Releases](https://github.com/brunostjohn/kindle-thing/releases) (macOS, Windows, and Linux `aarch64` / `amd64`), or build from source below.

1. Drop comic folders or `.cbz`, `.epub`, `.mobi`, `.azw3`, or `.kfx` files into the window (or use **Comic folder** / **Book files**).
2. Reading direction is auto-detected. Click any book to edit its title, author, direction, or compression, or open **Settings** for spread handling (`Keep` default, `Split`, or `Rotate`), margin cropping, webtoon slicing, and the Colorsoft rainbow eraser.
3. Click **Convert only** to prepare books offline, or **Convert & copy** with your Kindle plugged in over USB.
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

Kindle Thing bundles its headless, GPU/SIMD-accelerated CLI (`kt`, crate `crates/kt-cli`, zero GUI dependencies) directly inside every macOS `.dmg`, Windows `.msi` (automatically added to `PATH`), and Linux `.AppImage` release — and updates it alongside the app:

```sh
cargo build --release -p kt-cli
./target/release/kt --help
```

- **Global AI agent skill installer:** open **Settings → CLI & AI agents → Install skill** (or run `kt config install-skill`) to install the `kindle-thing-cli` skill globally into `~/.agents/skills/` and `~/.claude/skills/`. Once installed, it automatically stays in sync whenever Kindle Thing updates.
- **Dual-mode output contract:** `stdout` emits clean human tables on a TTY and a single structured JSON envelope (`--json` or auto-detected when piped, with `--ndjson` and `--fields` projection). `stderr` streams live animated progress bars on a TTY or throttled **NDJSON progress events** (`start`, `item_start`, `progress` with `pct`/`pages/s`/`MB/s`/`eta_ms`, `item_done`, `done`) when piped or passed `--progress ndjson`.
- **Full end-to-end capabilities:** `kt book` (`inspect`, `convert`, `merge`, `split`, `fetch-url`), `kt device` (`status`, `books`, `send`, `delete`, `meta`, `auto-group`, `pull`, `clippings`, `vocab`, `backup`, `fonts`, `eject`), `kt online` (`search`, `comic-info`, `download`, `auth`), `kt calibre`, `kt metadata`, `kt config` (`doctor`, `set`, `show`, `install-skill`), `kt models`, plus runtime self-description via `kt schema --json` and `kt guide`.
- **Docs & Agent Skill:** See [docs/CLI.md](docs/CLI.md) for the full reference and [skills/kindle-thing-cli/SKILL.md](skills/kindle-thing-cli/SKILL.md) for the ready-to-use Agent Skill.

<p align="right">(<a href="#readme-top">back to top</a>)</p>

## Building

`cargo run` should cut it (with a stable Rust `1.90+` toolchain).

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
cargo test --locked
cargo test --locked --features fake-ui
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
- [mtp-rs](https://crates.io/crates/mtp-rs) and [nusb](https://crates.io/crates/nusb)
- [image](https://crates.io/crates/image) and [jpeg-encoder](https://crates.io/crates/jpeg-encoder)
- [html5ever](https://crates.io/crates/html5ever), [roxmltree](https://crates.io/crates/roxmltree), and [zip](https://crates.io/crates/zip)

<p align="right">(<a href="#readme-top">back to top</a>)</p>

---

Amazon, Kindle, Kindle Scribe, and Kindle Colorsoft are trademarks of Amazon.com, Inc. or its affiliates. This project claims no ownership of them and intends no infringement.
