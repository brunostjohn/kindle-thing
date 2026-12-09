use super::css_parse::CssProps;
use super::inline_walk::walk_inline_nodes;
use super::style_key::StyleKey;
use super::types::{DraftWalkState, InlineSpan};
use crate::epub_rich::RichCssProps;
use kt_kvg::{KvgDrawing, MathMlBlock};
use markup5ever_rcdom::Handle;
use std::rc::Rc;

#[derive(Clone, Default)]
pub(super) struct InlineFormat {
    pub(super) italic: bool,
    pub(super) bold: bool,
    pub(super) underline: bool,
    pub(super) strike: bool,
    pub(super) mono: bool,
    pub(super) baseline: u8,
    pub(super) font_size_milli: Option<i32>,
    pub(super) href: Option<String>,
    pub(super) is_note_ref: bool,
    pub(super) ruby_text: Option<String>,
    pub(super) rich: Option<Box<RichCssProps>>,
}

impl InlineFormat {
    #[inline]
    pub(super) fn is_plain(&self) -> bool {
        !self.italic
            && !self.bold
            && !self.underline
            && !self.strike
            && !self.mono
            && self.baseline == 0
            && self.font_size_milli.is_none()
            && self.href.is_none()
            && !self.is_note_ref
            && self.ruby_text.is_none()
            && self.rich.is_none()
    }

    #[inline]
    pub(super) fn rich_mut(&mut self) -> &mut RichCssProps {
        self.rich.get_or_insert_with(Default::default)
    }

    pub(super) fn to_style_key(&self) -> Option<StyleKey> {
        let mut sk = StyleKey {
            italic: self.italic,
            bold: if self.bold { 2 } else { 0 },
            underline: self.underline,
            strikethrough: self.strike,
            font_family_mono: self.mono,
            baseline: self.baseline,
            font_size_milli: self.font_size_milli.unwrap_or(0),
            is_inline: true,
            rich: self.rich.clone(),
            ..Default::default()
        };
        if self.baseline != 0 {
            sk.font_size_milli = self.font_size_milli.unwrap_or(833);
            sk.line_height_milli = 1000;
        } else if self.mono && self.font_size_milli.is_none() {
            // Optically match Kindle monospace (`Courier`) x-height to body serif text
            // and keep inline code spaces proportionate.
            sk.font_size_milli = 850;
        }
        if sk.is_empty_inline() { None } else { Some(sk) }
    }
}

pub(super) type InlineImage = (String, String, Option<String>, CssProps);
pub(super) type InlineKvg = (KvgDrawing, Option<String>, CssProps);
pub(super) type InlineMath = (MathMlBlock, Option<String>, CssProps);
pub(super) type CollectedInline = (
    String,
    Vec<InlineSpan>,
    Vec<InlineImage>,
    Vec<InlineKvg>,
    Vec<InlineMath>,
);
pub(super) type CollectedSegments = (
    Vec<InlineSegment>,
    Vec<InlineImage>,
    Vec<InlineKvg>,
    Vec<InlineMath>,
);

pub(super) enum InlineSegment {
    Text {
        text: String,
        spans: Vec<InlineSpan>,
    },
    MathBlock(MathMlBlock, Option<String>, CssProps),
}

enum PendingSpace {
    None,
    Plain,
    Styled(Rc<InlineFormat>),
}

pub(super) struct InlineAccum {
    pub(super) text: String,
    pub(super) char_len: usize,
    pub(super) spans: Vec<InlineSpan>,
    pub(super) segments: Vec<InlineSegment>,
    pub(super) images: Vec<InlineImage>,
    pub(super) kvgs: Vec<InlineKvg>,
    pub(super) maths: Vec<InlineMath>,
    pending_space: PendingSpace,
    pub(super) preserve_ws: bool,
    pub(super) force_inline_math: bool,
    pub(super) split_on_block_math: bool,
}

impl InlineAccum {
    pub(super) fn new(
        preserve_ws: bool,
        force_inline_math: bool,
        split_on_block_math: bool,
    ) -> Self {
        Self {
            text: String::new(),
            char_len: 0,
            spans: Vec::new(),
            segments: Vec::new(),
            images: Vec::new(),
            kvgs: Vec::new(),
            maths: Vec::new(),
            pending_space: PendingSpace::None,
            preserve_ws,
            force_inline_math,
            split_on_block_math,
        }
    }

    pub(super) fn flush_current_text_segment(&mut self) {
        self.pending_space = PendingSpace::None;
        while self.text.ends_with('\n') && !self.preserve_ws {
            self.text.pop();
            self.char_len = self.char_len.saturating_sub(1);
        }
        let total_chars = self.char_len;
        for sp in &mut self.spans {
            if sp.offset >= total_chars {
                sp.len = 0;
            } else if sp.offset + sp.len > total_chars {
                sp.len = total_chars - sp.offset;
            }
        }
        self.spans.retain(|s| s.len > 0);
        let text = std::mem::take(&mut self.text);
        let spans = std::mem::take(&mut self.spans);
        self.char_len = 0;
        if !text.is_empty() {
            self.segments.push(InlineSegment::Text { text, spans });
        }
    }

    pub(super) fn finish_segments(mut self) -> CollectedSegments {
        self.flush_current_text_segment();
        (self.segments, self.images, self.kvgs, self.maths)
    }

    fn append_span(&mut self, offset: usize, len: usize, fmt: &InlineFormat) {
        if len == 0 || fmt.is_plain() {
            return;
        }
        let style = fmt.to_style_key();
        if style.is_none() && fmt.href.is_none() && fmt.ruby_text.is_none() {
            return;
        }
        if fmt.ruby_text.is_none()
            && let Some(last) = self.spans.last_mut()
            && last.offset + last.len == offset
            && last.style == style
            && last.href == fmt.href
            && last.is_note_ref == fmt.is_note_ref
            && last.ruby_text.is_none()
        {
            last.len += len;
            return;
        }
        self.spans.push(InlineSpan {
            offset,
            len,
            style,
            href: fmt.href.clone(),
            is_note_ref: fmt.is_note_ref,
            ruby_text: fmt.ruby_text.clone(),
        });
    }

    pub(super) fn push_str(&mut self, raw: &str, fmt: &Rc<InlineFormat>) {
        if raw.is_empty() {
            return;
        }
        let is_plain = fmt.is_plain();
        if self.preserve_ws {
            let start = self.char_len;
            if !raw.contains('\r') {
                self.text.push_str(raw);
                self.char_len += if raw.is_ascii() {
                    raw.len()
                } else {
                    raw.chars().count()
                };
            } else {
                for seg in raw.split('\r') {
                    self.text.push_str(seg);
                    self.char_len += if seg.is_ascii() {
                        seg.len()
                    } else {
                        seg.chars().count()
                    };
                }
            }
            if !is_plain {
                self.append_span(start, self.char_len - start, fmt);
            }
            return;
        }

        let bytes = raw.as_bytes();
        let Some(first_non_ws) = bytes.iter().position(|b| !b.is_ascii_whitespace()) else {
            if matches!(self.pending_space, PendingSpace::None)
                && self.char_len > 0
                && !self.text.ends_with('\n')
            {
                self.pending_space = if is_plain {
                    PendingSpace::Plain
                } else {
                    PendingSpace::Styled(Rc::clone(fmt))
                };
            }
            return;
        };
        let last_non_ws = bytes
            .iter()
            .rposition(|b| !b.is_ascii_whitespace())
            .unwrap();
        let has_leading_ws = first_non_ws > 0;
        let has_trailing_ws = last_non_ws + 1 < bytes.len();

        let mut emit_leading_space_under_fmt = false;
        match std::mem::replace(&mut self.pending_space, PendingSpace::None) {
            PendingSpace::None => {
                if has_leading_ws && self.char_len > 0 && !self.text.ends_with('\n') {
                    emit_leading_space_under_fmt = true;
                }
            }
            PendingSpace::Plain => {
                self.text.push(' ');
                self.char_len += 1;
            }
            PendingSpace::Styled(prev_fmt) => {
                if Rc::ptr_eq(&prev_fmt, fmt) {
                    emit_leading_space_under_fmt = true;
                } else {
                    let sp_off = self.char_len;
                    self.text.push(' ');
                    self.char_len += 1;
                    self.append_span(sp_off, 1, &prev_fmt);
                }
            }
        }

        let span_start = self.char_len;
        if emit_leading_space_under_fmt {
            self.text.push(' ');
            self.char_len += 1;
        }

        // Collapse internal ASCII whitespace runs into a single ' ' and emit ONE contiguous span.
        let inner = &raw[first_non_ws..=last_non_ws];
        let ib = inner.as_bytes();
        let mut i = 0usize;
        while i < ib.len() {
            let word_start = i;
            while i < ib.len() && !ib[i].is_ascii_whitespace() {
                i += 1;
            }
            let word = &inner[word_start..i];
            self.text.push_str(word);
            self.char_len += if word.is_ascii() {
                word.len()
            } else {
                word.chars().count()
            };
            if i < ib.len() {
                while i < ib.len() && ib[i].is_ascii_whitespace() {
                    i += 1;
                }
                self.text.push(' ');
                self.char_len += 1;
            }
        }

        if !is_plain {
            self.append_span(span_start, self.char_len - span_start, fmt);
        }

        if has_trailing_ws && self.char_len > 0 && !self.text.ends_with('\n') {
            self.pending_space = if is_plain {
                PendingSpace::Plain
            } else {
                PendingSpace::Styled(Rc::clone(fmt))
            };
        }
    }

    pub(super) fn push_newline(&mut self) {
        self.pending_space = PendingSpace::None;
        if self.char_len > 0 {
            self.text.push('\n');
            self.char_len += 1;
        }
    }
}

pub(super) fn collect_inline_with_opts(
    node: &Handle,
    state: &mut DraftWalkState<'_>,
    preserve_ws: bool,
    force_inline_math: bool,
) -> CollectedInline {
    let mut acc = InlineAccum::new(preserve_ws, force_inline_math, false);
    {
        let children = node.children.borrow();
        walk_inline_nodes(&children, state, &mut acc);
    }
    while acc.text.ends_with('\n') && !preserve_ws {
        acc.text.pop();
        acc.char_len = acc.char_len.saturating_sub(1);
    }
    let total_chars = acc.char_len;
    for sp in &mut acc.spans {
        if sp.offset >= total_chars {
            sp.len = 0;
        } else if sp.offset + sp.len > total_chars {
            sp.len = total_chars - sp.offset;
        }
    }
    acc.spans.retain(|s| s.len > 0);
    (acc.text, acc.spans, acc.images, acc.kvgs, acc.maths)
}

pub(super) fn collect_inline_segments(
    node: &Handle,
    state: &mut DraftWalkState<'_>,
    preserve_ws: bool,
) -> CollectedSegments {
    let mut acc = InlineAccum::new(preserve_ws, false, !preserve_ws);
    {
        let children = node.children.borrow();
        walk_inline_nodes(&children, state, &mut acc);
    }
    acc.finish_segments()
}
