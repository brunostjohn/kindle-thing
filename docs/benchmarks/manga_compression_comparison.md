# Manga & Comic Conversion Benchmarks (Kindle Thing vs. KCC v13.0.4 & Legacy `main`)

> Machine-readable dataset: [`manga_compression_comparison.json`](./manga_compression_comparison.json)

Benchmarked across **5 full real-world manga volumes** (**1,566 pages**, **340.36 MB** source CBZs — 4 B&W volumes + 1 full-color volume) on **Apple M4 Max (16-core, Metal GPU, `--release`)**, comparing Kindle Thing's GPU/SIMD pipeline & Smart Compression profiles (`Default`, `Crisp`, `Compact`) against **Kindle Comic Converter (KCC) v13.0.4** (with Kindle Previewer 3 `kindlegen` and `--mozjpeg`) and Kindle Thing's pre-upgrade baseline (`main` @ `e7c20f8`).

---

## Landing-Page Headline Metrics

- **Up to 9.1× faster than KCC** — 5 full volumes (1,566 pages) converted to native KFX in **10.55s** (148.4 pages/sec) vs. **95.78s** for KCC `--mozjpeg` (16.4 pages/sec).
- **22.5% smaller files out of the box (`Default`)** — **342.87 MB** vs. **442.67 MB** for KCC `--mozjpeg` on matched targets (Paperwhite 12 for B&W, Colorsoft for color), and **13.6% smaller** than legacy Kindle Thing (`396.84 MB`).
- **38.3% smaller in `Compact` mode** — **273.34 MB** across 5 volumes (-19.7% vs. the original source CBZs, in **9.78s**).
- **Up to 39.9% smaller on Kindle Colorsoft (`Default`) / 52.7% smaller (`Compact`)** — **300.57 MB** (`Default`) and **236.53 MB** (`Compact`) vs. **499.84 MB** for KCC Colorsoft `--mozjpeg` (9.1× faster: **11.33s** vs. **102.81s**).
- **Full-color manga shrinks 44.0% from source** — *Death Note (Official Colored) Vol. 1* drops from **91.26 MB** CBZ to **51.08 MB** KFX in **Default** (**42.11 MB** in **Compact**) with Kaleido 3 Oklab Vivid enhancement and Rainbow Eraser active.
- **Zero bloat even in archival `Crisp` mode** — **402.65 MB** (-9.0% smaller than KCC `--mozjpeg`) while preserving lossless 1/2/4-bit PNGs and ultra-high-PSNR halftone fidelity.

---

## 5-Volume Comparison (Fair Device-Matched Targets)

*4 B&W manga volumes converted for **Kindle Paperwhite 12** (`KPW6` in KCC); 1 Official Colored volume converted for **Kindle Colorsoft** (`KCS` in KCC).*

| Volume (Pages · Native) | Source CBZ | KCC v13.0.4 `--mozjpeg` | Legacy `main` (`e7c20f8`) | Kindle Thing **Default** | Kindle Thing **Crisp** | Kindle Thing **Compact** |
|---|---:|---:|---:|---:|---:|---:|
| **Death Note (Colored) Vol. 1** (107p · 1903x1500 Color) | 91.26 MB | 59.78 MB (12.8s) | 69.07 MB (0.51s) | **51.08 MB** (-14.6% vs KCC, 1.32s) | 60.36 MB (1.21s) | **42.11 MB** (-29.6% vs KCC, 1.20s) |
| **Death Note Vol. 3** (559p · 741x1100 B&W) | 105.02 MB | 161.44 MB (36.6s) | 137.49 MB (1.03s) | **122.24 MB** (-24.3% vs KCC, 3.84s) | 142.36 MB (3.69s) | **97.14 MB** (-39.8% vs KCC, 3.25s) |
| **Death Note Vol. 4** (227p · 1066x1600 B&W) | 44.48 MB | 67.82 MB (14.0s) | 57.67 MB (0.44s) | **51.45 MB** (-24.1% vs KCC, 1.47s) | 61.33 MB (1.39s) | **40.52 MB** (-40.3% vs KCC, 1.39s) |
| **Death Note Vol. 5** (217p · 1066x1600 B&W) | 43.00 MB | 66.02 MB (13.4s) | 56.01 MB (0.43s) | **49.95 MB** (-24.3% vs KCC, 1.45s) | 59.79 MB (1.36s) | **39.29 MB** (-40.5% vs KCC, 1.38s) |
| **Fullmetal Alchemist Vol. 1** (456p · 900x1350 B&W) | 56.60 MB | 87.62 MB (18.9s) | 76.60 MB (0.62s) | **68.15 MB** (-22.2% vs KCC, 2.47s) | 78.81 MB (2.20s) | **54.28 MB** (-38.1% vs KCC, 2.56s) |
| **Total (1,566 pages)** | **340.36 MB** | **442.67 MB** (95.8s) | **396.84 MB** (3.03s) | **342.87 MB** (**-22.5%** vs KCC, **10.55s**) | **402.65 MB** (-9.0% vs KCC, 9.86s) | **273.34 MB** (**-38.3%** vs KCC, **9.78s**) |

---

## All-5 Volumes on Kindle Colorsoft (Kaleido 3)

On Colorsoft, KCC writes 3-channel RGB JPEGs even for B&W manga, inflating B&W pages with chroma overhead. Kindle Thing detects per-page monochrome content, strips phantom chroma noise via Rainbow Eraser, and encodes B&W pages with its grayscale / indexed tiers while applying Oklab Kaleido Vivid enhancement to color covers and full-color pages.

| Metric | KCC Colorsoft `--mozjpeg` | Legacy `main` | Kindle Thing **Default** | Kindle Thing **Crisp** | Kindle Thing **Compact** |
|---|---:|---:|---:|---:|---:|
| **Total Size (1,566p)** | 499.84 MB | 374.08 MB | **300.57 MB** (**-39.9%** vs KCC) | 379.30 MB (-24.1% vs KCC) | **236.53 MB** (**-52.7%** vs KCC) |
| **Total Time** | 102.8s | 3.70s | **11.33s** (**9.1× faster**) | 11.64s (8.8× faster) | **11.00s** (**9.3× faster**) |
| **Throughput** | 15.2 p/s | 423.7 p/s | **138.3 p/s** | 134.5 p/s | **142.3 p/s** |

*Note: For Kindle Scribe Colorsoft with HDV tiles (`1860×2480`), Death Note (Official Colored) Vol. 1 comes out to **52.54 MB** in **1.22s** (vs. 71.08 MB on legacy `main`).*

---

## B&W Smart Compression Tier Mix (4 B&W Volumes, 1,459 Pages, Paperwhite 12)

| Profile | 1-bit PNG | 2-bit PNG | 4-bit Gray PNG | Trellis / Smart JPEG | Total Output | vs. KCC Default (no `--mozjpeg`) | vs. KCC `--mozjpeg` |
|---|---:|---:|---:|---:|---:|---:|---:|
| **Default** | 11p (3.1 KB) | 12p (92.8 KB) | 153p (32.71 MB) | 1,283p (242.89 MB) | **291.79 MB** | **-27.0%** (vs. 399.64 MB) | **-23.8%** (vs. 382.89 MB) |
| **Crisp** | 11p (3.1 KB) | 9p (40.6 KB) | 1,001p (235.00 MB) | 438p (91.15 MB) | **342.29 MB** | **-14.4%** (vs. 399.64 MB) | **-10.6%** (vs. 382.89 MB) |
| **Compact** | 20p (27.6 KB) | 15p (520.6 KB) | 1p (0.18 MB) | 1,423p (214.41 MB) | **231.23 MB** | **-42.1%** (vs. 399.64 MB) | **-39.6%** (vs. 382.89 MB) |

---

## Single-Page Spotlights

| Page | Source CBZ | KCC `--mozjpeg` | Legacy `main` | **Default** | **Crisp** | **Compact** |
|---|---:|---:|---:|---:|---:|---:|
| **Death Note Vol. 4 p.1** — Full-color cover on B&W manga (Paperwhite 12)* | 200.4 KB | 110.4 KB (Grayscale JPEG) | 227.7 KB (RGB 4:4:4 JPEG) | **220.8 KB** (RGB 4:4:4 JPEG, -3.0% vs main) | — | — |
| **Death Note Vol. 4 p.139** — Light close-up — fine hair, screentone & ink | 202.0 KB | 400.2 KB (Grayscale JPEG) | 326.7 KB (Grayscale JPEG) | **182.2 KB** (-54.5% KCC) | 211.6 KB (Grayscale JPEG) | **131.3 KB** (-67.2% KCC) |
| **Death Note Vol. 4 p.21** — Cassette / lettering — crisp typography & solid tones | 173.7 KB | 298.6 KB (Grayscale JPEG) | 201.4 KB (Grayscale JPEG) | **177.7 KB** (-40.5% KCC) | 233.9 KB (4-bit Gray PNG) | **135.8 KB** (-54.5% KCC) |
| **Death Note Vol. 4 p.86** — Dense cross-hatching & screentone | 430.7 KB | 570.8 KB (Grayscale JPEG) | 470.1 KB (Grayscale JPEG) | **479.4 KB** (-16.0% KCC) | 544.7 KB (Grayscale JPEG) | **366.5 KB** (-35.8% KCC) |
| **Death Note (Official Colored) Vol. 1 p.47** — Shinigami Realm — dark full-bleed color | 1333.9 KB | — | 976.6 KB (RGB 4:2:0 JPEG) | **710.3 KB** (-46.7% src) | 844.0 KB (RGB 4:2:0 JPEG) | **580.5 KB** (-56.5% src) |
| **Death Note (Official Colored) Vol. 1 p.59** — Light & Ryuk — high-contrast color + speech bubbles | 1225.1 KB | — | 930.6 KB (RGB 4:2:0 JPEG) | **678.7 KB** (-44.6% src) | 803.2 KB (RGB 4:2:0 JPEG) | **555.7 KB** (-54.6% src) |

*\*Kindle Thing intentionally preserves full-color RGB 4:4:4 covers for library thumbnails & Kindle sync while KCC converts covers on `KPW6` to grayscale.*

---

## Methodology & Reproducibility

- **Hardware**: Apple M4 Max (16 CPU cores, 48 GB unified memory, Metal GPU via `wgpu`), macOS.
- **Build**: Rust `1.96.1` (`--release`), native KFX comic packager, Metal compute shaders + NEON SIMD.
- **KCC Baseline**: KCC `v13.0.4` (`25413b6`) invoking Kindle Previewer 3 `kindlegen` for MOBI/KF8 packaging:
  - Paperwhite 12 default: `kcc-c2e.py -p KPW6 -m -f MOBI`
  - Paperwhite 12 MozJPEG: `kcc-c2e.py -p KPW6 -m -f MOBI --mozjpeg`
  - Colorsoft MozJPEG: `kcc-c2e.py -p KCS -m -f MOBI --mozjpeg`
- **Kindle Thing Profiles**: Smart Compression (`Default`, `Crisp`, `Compact`) with `InkWeight::Subtle` on all runs; `ColorProfile::Vivid` + `rainbow_eraser: true` on Colorsoft and Scribe Colorsoft.
- **No copyrighted scan assets** are stored in this repository; only numerical benchmark measurements are recorded here.
