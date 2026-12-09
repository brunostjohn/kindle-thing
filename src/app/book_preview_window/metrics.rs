use super::{BookPreviewWindow, MAX_FONT_SCALE_PCT, MIN_FONT_SCALE_PCT};
use crate::{
    app::components::preview_serif_family,
    engine::typography::{
        CustomCssOverrides, LiveTextAlign, PreviewViewport, ReadingPreset, TypographyConfig,
    },
};
use gpui_kit::{component::ActiveTheme as _, *};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PaginationKey {
    pub request_gen: u64,
    pub section_index: usize,
    pub viewport: PreviewViewport,
    pub font_scale_pct: u16,
    pub apply_processing: bool,
    pub typography_fp: String,
    pub css_hash: u64,
}

#[derive(Clone, Debug)]
pub(super) struct StyledWord {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub strike: bool,
    pub underline: bool,
}

#[derive(Clone, Debug)]
pub(super) struct StyledLine {
    pub words: Vec<StyledWord>,
    pub is_last: bool,
}

#[derive(Clone, Debug)]
pub(super) enum PageItem {
    Heading {
        lines: Vec<String>,
        font_px: f32,
        line_h: f32,
        align: LiveTextAlign,
        show_rule: bool,
        height_px: f32,
    },
    DropCapLead {
        drop_char: char,
        drop_w: f32,
        drop_h: f32,
        top_lines: Vec<StyledLine>,
        narrow_w: f32,
        align: LiveTextAlign,
        height_px: f32,
    },
    BodyLine {
        line: StyledLine,
        avail_w: f32,
        indent_px: f32,
        align: LiveTextAlign,
        is_para_end: bool,
        para_gap_px: f32,
        height_px: f32,
    },
    BlockquoteLine {
        text: String,
        is_first: bool,
        is_last: bool,
        height_px: f32,
    },
    CodeBlock {
        lines: Vec<String>,
        code_px: f32,
        code_lh: f32,
        height_px: f32,
    },
    ListItemLine {
        marker: Option<String>,
        line: StyledLine,
        height_px: f32,
    },
    HorizontalRule {
        height_px: f32,
    },
    Image {
        block_idx: usize,
        render_w: f32,
        render_h: f32,
        alt: String,
        height_px: f32,
    },
    Table {
        rows: Vec<Vec<String>>,
        height_px: f32,
    },
}

impl PageItem {
    pub fn height_px(&self) -> f32 {
        match self {
            Self::Heading { height_px, .. }
            | Self::DropCapLead { height_px, .. }
            | Self::BodyLine { height_px, .. }
            | Self::BlockquoteLine { height_px, .. }
            | Self::CodeBlock { height_px, .. }
            | Self::ListItemLine { height_px, .. }
            | Self::HorizontalRule { height_px }
            | Self::Image { height_px, .. }
            | Self::Table { height_px, .. } => *height_px,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct PaginatedPage {
    pub items: Vec<PageItem>,
}

pub(super) struct ReflowMetrics {
    pub screen_w: f32,
    pub screen_h: f32,
    pub pad_left: f32,
    pub pad_right: f32,
    pub content_w: f32,
    pub body_px: f32,
    pub line_step_px: f32,
    pub para_gap_px: f32,
    pub indent_px: f32,
    pub text_align: LiveTextAlign,
    pub tracking_px: f32,
    pub code_px: f32,
    pub code_lh: f32,
    pub header_h: f32,
    pub footer_h: f32,
    pub body_avail_h: f32,
    pub body_family: SharedString,
    pub mono_family: SharedString,
}

impl BookPreviewWindow {
    pub(super) fn compute_reflow_metrics(
        &self,
        effective_css: &CustomCssOverrides,
        publisher_sans: bool,
        cx: &App,
    ) -> ReflowMetrics {
        let config = if self.apply_processing {
            &self.typography
        } else {
            &TypographyConfig::default()
        };

        let (screen_w, screen_h, base_pad_x, base_font_px) = match self.viewport {
            PreviewViewport::Paperwhite => (408.0f32, 544.0f32, 28.0f32, 13.8f32),
            PreviewViewport::Scribe => (432.0f32, 576.0f32, 32.0f32, 13.4f32),
            PreviewViewport::Basic => (368.0f32, 496.0f32, 24.0f32, 13.2f32),
        };

        let body_family: SharedString = if self.apply_processing {
            match config.preset {
                ReadingPreset::Modern | ReadingPreset::Accessible => cx.theme().font_family.clone(),
                ReadingPreset::Publisher => {
                    if publisher_sans {
                        cx.theme().font_family.clone()
                    } else {
                        preview_serif_family()
                    }
                }
                ReadingPreset::Novel | ReadingPreset::Compact | ReadingPreset::Technical => {
                    preview_serif_family()
                }
            }
        } else if publisher_sans {
            cx.theme().font_family.clone()
        } else {
            preview_serif_family()
        };
        let mono_family = cx.theme().mono_font_family.clone();

        let font_scale = self
            .font_scale_pct
            .clamp(MIN_FONT_SCALE_PCT, MAX_FONT_SCALE_PCT) as f32
            / 100.0;
        let compact_mult = if self.apply_processing && config.preset == ReadingPreset::Compact {
            0.92f32
        } else {
            1.0f32
        };
        let css_font_mult = effective_css.font_size_mult.unwrap_or(1.0);
        let body_px = (base_font_px * font_scale * compact_mult * css_font_mult).clamp(10.0, 22.0);
        let em_px = body_px;

        let ml_extra = effective_css
            .margin_left
            .map_or(0.0, |l| l.to_px(em_px, screen_w))
            .clamp(-base_pad_x * 0.5, screen_w * 0.20);
        let mr_extra = effective_css
            .margin_right
            .map_or(0.0, |l| l.to_px(em_px, screen_w))
            .clamp(-base_pad_x * 0.5, screen_w * 0.20);
        let pad_left = (base_pad_x + ml_extra).clamp(12.0, screen_w * 0.30);
        let pad_right = (base_pad_x + mr_extra).clamp(12.0, screen_w * 0.30);
        let content_w = (screen_w - pad_left - pad_right).max(160.0);

        let line_height_ratio = effective_css.line_height.unwrap_or_else(|| {
            config
                .effective_line_height_pct()
                .map_or(1.45, |pct| pct as f32 / 100.0)
        });
        let line_step_px = (body_px * line_height_ratio).max(body_px * 1.18);

        let para_gap_px = if let Some(len) = effective_css.margin_bottom {
            len.to_px(em_px, content_w).clamp(0.0, em_px * 2.2)
        } else {
            let eff_ps = if !self.apply_processing
                || config.is_noop()
                || (config.preset == ReadingPreset::Publisher && config.paragraph_spacing_pct == 0)
            {
                30u16
            } else {
                config.effective_paragraph_spacing_pct()
            };
            (eff_ps as f32 / 100.0) * em_px
        };

        let indent_px = if let Some(len) = effective_css.text_indent {
            len.to_px(em_px, content_w).clamp(0.0, content_w * 0.26)
        } else {
            let eff_pi = if !self.apply_processing
                || config.is_noop()
                || (config.preset == ReadingPreset::Publisher && config.paragraph_indent_pct == 0)
            {
                100u16
            } else {
                config.effective_paragraph_indent_pct()
            };
            ((eff_pi as f32 / 100.0) * em_px).clamp(0.0, content_w * 0.26)
        };

        let text_align = effective_css
            .text_align
            .unwrap_or(match config.justify_text {
                Some(true) | None => LiveTextAlign::Justify,
                Some(false) => LiveTextAlign::Left,
            });

        let tracking_em = effective_css
            .letter_spacing_em
            .unwrap_or(config.effective_letter_spacing_milli_em() as f32 / 1000.0);
        let tracking_px = (tracking_em * em_px).clamp(0.0, 2.5);

        let code_scale_mult = config.effective_code_scale_pct() as f32 / 100.0;
        let css_code_mult = effective_css.code_font_size_mult.unwrap_or(1.0);
        let code_px = (body_px * code_scale_mult * css_code_mult * 0.86).clamp(9.0, 17.0);
        let code_lh = (code_px * 1.38).max(12.0);

        let header_h = 26.0f32;
        let footer_h = 24.0f32;
        let body_avail_h = (screen_h - header_h - footer_h - 14.0).max(160.0);

        ReflowMetrics {
            screen_w,
            screen_h,
            pad_left,
            pad_right,
            content_w,
            body_px,
            line_step_px,
            para_gap_px,
            indent_px,
            text_align,
            tracking_px,
            code_px,
            code_lh,
            header_h,
            footer_h,
            body_avail_h,
            body_family,
            mono_family,
        }
    }
}
