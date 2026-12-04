# Kindle Thing

A standalone native Rust desktop app for macOS, Windows, and Linux (`aarch64` & `amd64`) for preparing and copying books to the Kindle Scribe.

The primary action is **Convert & copy**. A compact left rail shows the connected
Kindle and the available software. The main surface contains a file drop zone and
the book queue. Selecting a queued book opens its title, author, reading direction,
and compression controls. Completed books show their verified copy status.

The visual direction follows shadcn: neutral zinc surfaces, a near-black primary
button, thin borders, restrained rounded corners, and one green success color.
No decorative dashboard metrics or fabricated library content.

Light and dark palettes share semantic surface, text, border, and status roles.
Normal and muted text meet 4.5:1 contrast on the main surfaces in both palettes.
The app follows the system unless the user overrides it in View → Appearance;
the preference is persisted independently from the queue. The transparent native
title bar uses the same background as the app. Sidebar rows share one left edge,
with 12-point icon/label spacing and 8 points between destinations.

The app icon uses three SVG layers composed in Apple Icon Composer: an amber
book cover, ivory pages, and a bookmark on a charcoal background. The `.icon`
document is the source for both `Assets.car` and the fallback ICNS in the bundle.

Rust owns the entire stack in-process: the GPUI interface, queue persistence,
image preparation, Amazon Ion 1.0 & KFX (`CONT` v2) serialization/validation,
EPUB 2/3 → reflowable KFX compilation, EPUB/MOBI/AZW3/KFX metadata inspection,
and pure-Rust USB MTP transfers via `mtp-rs` (`nusb`). There is no Python
runtime, Calibre installation, Kindle Previewer, SQLite C FFI, or plugin
dependency.

Comic folders are naturally ordered and fully decoded before conversion. The
first page is the cover. Fixed-layout KFX preserves image dimensions, spreads,
and reading direction. Smart B&W compression detects monochrome pages (even
with mild paper tint), levels washed-out blacks to true `#000000` and dingy
paper to `#FFFFFF` (guarding dark/low-contrast scenes), and encodes compact
1-channel grayscale JPEGs while preserving pages with color artwork or colored
accents in full RGB. Ordinary EPUB books compile directly to validated
reflowable KFX (`PDOC`) in pure Rust. Native MOBI, AZW3, and KFX files are
validated and copied directly.

The worker holds one MTP session across a batch. It never overwrites a different
existing Kindle file, and verifies each uploaded copy's presence and exact byte
length over MTP without downloading the file back across USB.
Conversion is available without a connected device; completed output is retained
for a later copy. Explicit disconnect releases USB, and the app does not silently
reconnect after the user asks to eject.

Source files are read-only. Generated outputs, manifests, and detailed logs live
under the user's application data directory. Partial failures remain visible and
can be retried without recopying verified identical files.
