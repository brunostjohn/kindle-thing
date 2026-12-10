# Changelog

All notable changes to Kindle Thing are documented in this file.

## v0.5.0

### New Features

- **GPU/SIMD Comic & Manga Image Engine (Kaleido 3 & Carta V2):** Rebuilt the comic and manga processing pipeline on cross-platform `wgpu` compute shaders (Metal UMA, DirectX 12, Vulkan) and NEON/AVX2/SSE4.1 SIMD—delivering **2.6×–10× faster** conversions with firmware-validated color and monochrome tuning:
  - **Kaleido 3 Color Optimization:** Perceptual Oklab/Oklch vibrance and chromatic shadow lift (`Auto` / `Standard` / `Vivid` / `Hyper`) with neutral-paper and skin-tone protection, Mid-radius Clarity, Colorsoft 2D FFT Rainbow Eraser, and Kaleido-aware chroma subsampling.
  - **Smart Per-Page Compression (`Default` / `Crisp` / `Compact`):** Automatically selects per page between 1-bit PNG, 2-bit AA / custom-palette `PLTE` PNG, 4-bit Gradient-Smart E-Ink PNG (with flat-fill hysteresis and blue-noise dithering), cel-shaded indexed color `PLTE` PNG, or spatially-adaptive Trellis JPEG—smaller and sharper than KCC.
  - **Auto-Deskew, Ink & Text Weight, and Auto-Stitch Split Spreads:** Straightens crooked physical scans, reinforces thin Latin/CJK/furigana lettering while protecting halftone screentones, and automatically detects and stitches consecutive split double-page spreads (now on by default).
  - **GPU-Aware Low-Res Upscaling (`Auto` / `Off` / `GPU Fast` / `AI 2×`):** Bundles a pre-trained Waifu2x CUNet 2× ONNX super-resolution model (CoreML ANE/Metal on Apple Silicon, DirectML on Windows, WGSL GPU Fast fallback everywhere else). `Auto` automatically enables AI 2× when hardware GPU/ANE neural acceleration is available.
  - **Live Optical E-Ink Soft-Proofing:** Preview comics in simulated `Kaleido 3` or `Carta 16` reflectance right in the Comic Preview window.
- **Kindle Scribe 11″ B&W (2025) Support (#2):** Added native `Kindle Scribe (11" B&W, 2025)` (`scribe_11`, 1980×2640 B&W) with automatic serial-prefix detection across MTP, USB Mass Storage, and passive USB discovery (thanks @kurteous!).
- **Agent-Friendly `kt` CLI & Global AI Agent Skill Installer:** Added a full `clap`-based `kt` CLI packaged alongside the app on macOS, Windows, and Linux with structured JSON envelopes, live NDJSON progress streaming, schema introspection, and full book, comic, device, Calibre, online search/download, clippings, vocabulary, and config commands (`docs/CLI.md`). Install or auto-update the global `kindle-thing-cli` skill (`~/.agents/skills/` and `~/.claude/skills/`) and link `kt` to `PATH` straight from **Settings → CLI & AI agents**.
- **On-Device Kindle Tools & Offline Sidecars:** Added offline **X-Ray** and **Word Wise** sidecar generation, an in-place **PDOC → EBOK** upgrader with Amazon ASIN lookup, on-device **Auto-Group Series**, and improved multi-source metadata matching with Apple Books fallbacks.
- **Absurdly Large Archive Support & Automatic 2 GB Kindle Splitting:** True streaming archive ingestion and disk-backed `MediaSpool` allow multi-gigabyte comic omnibuses to convert without RAM spikes, automatically re-splitting outputs into Kindle-safe volumes whenever a converted file exceeds Kindle's ~2 GB limit.
- **Native Windows MSI Installer, Auto-Update Migration & Linux GPU AppImage:** Windows releases now ship as a per-user WiX `.msi` installer bundling the app, `kt.exe` on `PATH`, `DirectML.dll`, and ONNX models, with a seamless migrator (`kindle-thing-migrator.exe`) so existing `<= 0.4.0` standalone Windows users auto-upgrade cleanly into the installed app. Linux `.AppImage` now passes through host Vulkan/Mesa GPU drivers and bundles `kt` and ONNX models alongside macOS `.app`/`.dmg`.

### Improvements & Fixes

- **Realistic Kindle Preview Hardware Bezels:** Redesigned the Paperwhite (12th Gen), Scribe (2025), and Basic (11th Gen) preview frames across both Book Preview and the Preset Editor to accurately match real hardware proportions, flush vs. recessed screens, and wordmark placement.
- **Auto-Loaded Table of Contents:** EPUB Tables of Contents now load asynchronously when opening Book Details and expand automatically by default.
- **120fps UI & Settings Clarity:** Completed an app-wide 120fps virtualization and zero-clone sweep, renamed 1-bit/4-bit overrides to **Force 1-bit B&W PNG** / **Force 4-bit E-Ink PNG**, replaced dot indicators in the CLI & AI agents card with clear status pills, and set `cargo run` to launch the GUI binary by default.
- **Workspace Architecture & Faster CI:** Refactored into a modular Cargo workspace (`<= 500` LOC/file) with comprehensive KFX, large-file, and lifecycle invariant test suites, fast platform linkers (`mold` / `rust-lld` / `ld-prime`), and Thin LTO on CI with full Fat LTO reserved for releases.

**Full Changelog:** https://github.com/brunostjohn/kindle-thing/compare/v0.4.0...v0.5.0
