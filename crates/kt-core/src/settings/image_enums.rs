//! Image processing enums: sharpening, Kaleido 3 color profiles, and E-Ink preview soft-proofing.

use super::KindleModel;
use serde::{Deserialize, Serialize};

/// Unsharp-mask sharpening preset applied to comic pages after resizing for crisp E-Ink line art.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ComicSharpen {
    #[default]
    Off,
    Subtle,
    Medium,
    Crisp,
}

const ALL_COMIC_SHARPENS: [ComicSharpen; 4] = [
    ComicSharpen::Off,
    ComicSharpen::Subtle,
    ComicSharpen::Medium,
    ComicSharpen::Crisp,
];

impl ComicSharpen {
    pub const fn all() -> &'static [Self] {
        &ALL_COMIC_SHARPENS
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Subtle => "subtle",
            Self::Medium => "medium",
            Self::Crisp => "crisp",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Subtle => "Subtle",
            Self::Medium => "Medium",
            Self::Crisp => "Crisp",
        }
    }

    pub const fn amount(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Subtle => 0.35,
            Self::Medium => 0.65,
            Self::Crisp => 1.0,
        }
    }
}

/// Perceptual Oklab/Oklch color compensation profile for Kaleido 3 color E-Ink screens
/// (Colorsoft / Scribe Colorsoft) and book covers.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ColorProfile {
    /// Automatically selects `Vivid` on Colorsoft / Scribe Colorsoft and `Standard` on B&W Kindles.
    #[default]
    Auto,
    /// True ICC-converted sRGB with no synthetic vibrance boost.
    Standard,
    /// Kaleido 3 perceptual vibrance boost with neutral-paper protection, skin-tone roll-off,
    /// and chromatic shadow luminance lift.
    Vivid,
    /// Extra-vivid Kaleido 3 saturation & shadow pop for pale watercolors and lockscreen covers.
    Hyper,
}

const ALL_COLOR_PROFILES: [ColorProfile; 4] = [
    ColorProfile::Auto,
    ColorProfile::Standard,
    ColorProfile::Vivid,
    ColorProfile::Hyper,
];

impl ColorProfile {
    pub const fn all() -> &'static [Self] {
        &ALL_COLOR_PROFILES
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Standard => "standard",
            Self::Vivid => "vivid",
            Self::Hyper => "hyper",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Standard => "Standard",
            Self::Vivid => "Vivid",
            Self::Hyper => "Hyper",
        }
    }

    /// Resolve `Auto` into a concrete color profile for the target `KindleModel`.
    pub const fn resolve(self, model: KindleModel) -> Self {
        match self {
            Self::Auto => {
                if model.is_color() {
                    Self::Vivid
                } else {
                    Self::Standard
                }
            }
            other => other,
        }
    }

    /// Returns `true` when this concrete profile applies Oklab/Oklch Kaleido color enhancement.
    pub const fn is_boosted(self) -> bool {
        matches!(self, Self::Vivid | Self::Hyper)
    }
}

/// Semantic ink & text stroke weight enhancement for B&W comics & manga (protects screentones
/// and boosts thin Latin/CJK/furigana lettering & line art on 300-PPI E-Ink Carta screens).
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum InkWeight {
    #[default]
    Off,
    Subtle,
    Bold,
}

const ALL_INK_WEIGHTS: [InkWeight; 3] = [InkWeight::Off, InkWeight::Subtle, InkWeight::Bold];

impl InkWeight {
    pub const fn all() -> &'static [Self] {
        &ALL_INK_WEIGHTS
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Subtle => "subtle",
            Self::Bold => "bold",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Subtle => "Subtle",
            Self::Bold => "Bold",
        }
    }

    /// Fractional dark-erosion blend strength (`0.0` disabled, `0.16` subtle, `0.30` bold).
    pub const fn strength(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Subtle => 0.16,
            Self::Bold => 0.30,
        }
    }
}

/// Upscaling & JPEG artifact restoration strategy for low-resolution comic/manga sources
/// (e.g., 750–1150 px web chapters upscaled to 1264×1680 or 1860×2480 Kindle Scribe).
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ComicUpscale {
    /// Automatically picks `AI 2×` when hardware GPU/ANE neural acceleration is available
    /// (Apple Silicon CoreML or Windows DirectML GPU), and `GPU Fast` otherwise.
    #[default]
    Auto,
    Off,
    /// Pure-WGSL GPU 8×8 JPEG deblocking + structure-tensor edge-directed line sharpening (~2 ms).
    Fast,
    /// Pre-trained ONNX Waifu2x CUNet 2× (CoreML / DirectML / SIMD CPU; falls back to `Fast` offline).
    Ai,
}

const ALL_COMIC_UPSCALES: [ComicUpscale; 4] = [
    ComicUpscale::Auto,
    ComicUpscale::Off,
    ComicUpscale::Fast,
    ComicUpscale::Ai,
];

impl ComicUpscale {
    pub const fn all() -> &'static [Self] {
        &ALL_COMIC_UPSCALES
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
            Self::Fast => "fast",
            Self::Ai => "ai",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Off => "Off",
            Self::Fast => "GPU Fast",
            Self::Ai => "AI 2×",
        }
    }
}

/// Which pre-trained MIT ONNX neural super-resolution model(s) power `ComicUpscale::Auto` / `Ai`.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ComicAiModel {
    /// Default: fast 1×-space ArtCNN C4F32_DS on B&W manga pages (~138 p/s) + Waifu2x CUNet on
    /// color covers and color pages for maximum JPEG denoising.
    #[default]
    Hybrid,
    /// Fastest AI (~138 p/s): 1×-space ArtCNN C4F32_DS (MIT, 189 KB) for all pages (AI luma +
    /// linear-light Lanczos3 chroma on color pages).
    Artcnn,
    /// Maximum quality (~12 p/s): Optimized single-subgraph FP16 Waifu2x CUNet (MIT, 4.9 MB) for
    /// all B&W and color pages.
    Waifu2x,
}

const ALL_COMIC_AI_MODELS: [ComicAiModel; 3] = [
    ComicAiModel::Hybrid,
    ComicAiModel::Artcnn,
    ComicAiModel::Waifu2x,
];

impl ComicAiModel {
    pub const fn all() -> &'static [Self] {
        &ALL_COMIC_AI_MODELS
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::Artcnn => "artcnn",
            Self::Waifu2x => "waifu2x",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Hybrid => "Hybrid",
            Self::Artcnn => "ArtCNN (Fast)",
            Self::Waifu2x => "Waifu2x (Quality)",
        }
    }
}

/// Live optical E-Ink display simulation mode for the desktop Comic Preview window.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PreviewSoftProof {
    #[default]
    Off,
    /// Simulates Kindle Colorsoft / Scribe Colorsoft Kaleido 3 gamut, contrast, and 150-PPI CFA.
    Kaleido3,
    /// Simulates 16-level E-Ink Carta monochrome reflectance and contrast.
    Carta16,
}

const ALL_PREVIEW_SOFT_PROOFS: [PreviewSoftProof; 3] = [
    PreviewSoftProof::Off,
    PreviewSoftProof::Kaleido3,
    PreviewSoftProof::Carta16,
];

impl PreviewSoftProof {
    pub const fn all() -> &'static [Self] {
        &ALL_PREVIEW_SOFT_PROOFS
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Kaleido3 => "kaleido3",
            Self::Carta16 => "carta16",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Kaleido3 => "Kaleido 3",
            Self::Carta16 => "Carta 16",
        }
    }
}

/// Quality/size preset for Smart Per-Page Compression (`Default` / `Crisp` / `Compact`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SmartCompressionProfile {
    /// Tuned balanced default: crisp 300-PPI E-Ink readability with strong file-size reduction.
    #[default]
    Default,
    /// Archival / large-screen crispness: favors lossless 4-bit E-Ink PNG & higher edge PSNR.
    Crisp,
    /// Maximum storage savings: strict PNG-only-when-smaller, aggressive 1/2-bit AA & lean JPEG.
    Compact,
}

const ALL_SMART_COMPRESSION_PROFILES: [SmartCompressionProfile; 3] = [
    SmartCompressionProfile::Default,
    SmartCompressionProfile::Crisp,
    SmartCompressionProfile::Compact,
];

impl SmartCompressionProfile {
    pub const fn all() -> &'static [Self] {
        &ALL_SMART_COMPRESSION_PROFILES
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Crisp => "crisp",
            Self::Compact => "compact",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "Default",
            Self::Crisp => "Crisp",
            Self::Compact => "Compact",
        }
    }
}
