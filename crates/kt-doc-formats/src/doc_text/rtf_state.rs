use crate::doc_formats::{NormalizedBook, NormalizedChapter, xml_escape};
use kt_core::text::strip_html_tags;

#[derive(Clone, Debug)]
pub(super) struct RtfState {
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) underline: bool,
    pub(super) strike: bool,
    pub(super) small_caps: bool,
    pub(super) sup: bool,
    pub(super) sub: bool,
    pub(super) font_size_hp: u16, // half-points (24 = 12pt)
    pub(super) align: Option<&'static str>,
    pub(super) uc_skip: usize,
    pub(super) skip_group: bool,
    pub(super) dest: RtfDest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RtfDest {
    Body,
    Info,
    InfoTitle,
    InfoAuthor,
    InfoSubject,
    Footnote,
    Pict,
}

impl Default for RtfState {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            small_caps: false,
            sup: false,
            sub: false,
            font_size_hp: 24,
            align: None,
            uc_skip: 1,
            skip_group: false,
            dest: RtfDest::Body,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct RtfInlineStyle {
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) underline: bool,
    pub(super) strike: bool,
    pub(super) small_caps: bool,
    pub(super) sup: bool,
    pub(super) sub: bool,
}

impl RtfInlineStyle {
    pub(super) fn from_state(state: &RtfState) -> Self {
        Self {
            bold: state.bold,
            italic: state.italic,
            underline: state.underline,
            strike: state.strike,
            small_caps: state.small_caps,
            sup: state.sup,
            sub: state.sub,
        }
    }
}

#[derive(Default)]
pub(super) struct RtfParaBuf {
    html: String,
    run_style: RtfInlineStyle,
    run_text: String,
}

impl RtfParaBuf {
    fn flush_run(&mut self) {
        if self.run_text.is_empty() {
            return;
        }
        let mut s = xml_escape(&self.run_text);
        self.run_text.clear();
        if self.run_style.small_caps {
            s = format!("<span class=\"scaps\">{s}</span>");
        }
        if self.run_style.underline {
            s = format!("<u>{s}</u>");
        }
        if self.run_style.strike {
            s = format!("<s>{s}</s>");
        }
        if self.run_style.italic {
            s = format!("<em>{s}</em>");
        }
        if self.run_style.bold {
            s = format!("<strong>{s}</strong>");
        }
        if self.run_style.sup {
            s = format!("<sup>{s}</sup>");
        } else if self.run_style.sub {
            s = format!("<sub>{s}</sub>");
        }
        self.html.push_str(&s);
    }

    pub(super) fn push_char(&mut self, ch: char, style: RtfInlineStyle) {
        if !self.run_text.is_empty() && self.run_style != style {
            self.flush_run();
        }
        self.run_style = style;
        self.run_text.push(ch);
    }

    pub(super) fn push_raw_html(&mut self, raw: &str) {
        self.flush_run();
        self.html.push_str(raw);
    }

    pub(super) fn take_html(&mut self) -> String {
        self.flush_run();
        std::mem::take(&mut self.html)
    }
}

pub(super) fn push_rtf_char(
    ch: char,
    state: &RtfState,
    info_buf: &mut String,
    fn_buf: &mut String,
    cur_para: &mut RtfParaBuf,
    cur_para_max_fs: &mut u16,
) {
    if state.skip_group {
        return;
    }
    match state.dest {
        RtfDest::InfoTitle | RtfDest::InfoAuthor | RtfDest::InfoSubject => info_buf.push(ch),
        RtfDest::Footnote => fn_buf.push_str(&xml_escape(&ch.to_string())),
        RtfDest::Body => {
            if !ch.is_whitespace() {
                *cur_para_max_fs = (*cur_para_max_fs).max(state.font_size_hp);
            }
            cur_para.push_char(ch, RtfInlineStyle::from_state(state));
        }
        RtfDest::Info | RtfDest::Pict => {}
    }
}

pub(super) fn flush_rtf_para(
    cur_para: &mut RtfParaBuf,
    max_fs: &mut u16,
    align: &mut Option<&'static str>,
    blocks: &mut Vec<(u8, Option<&'static str>, String)>,
) {
    let html = cur_para.take_html();
    let trimmed = html.trim().to_owned();
    if !trimmed.is_empty() {
        let plain = strip_html_tags(&trimmed);
        let plain_len = plain.chars().count();
        let upper = plain.trim().to_ascii_uppercase();
        let is_chapter_label = upper.starts_with("CHAPTER ")
            || upper.starts_with("PART ")
            || upper.starts_with("BOOK ")
            || upper == "PROLOGUE"
            || upper == "EPILOGUE";
        let heading = if (*max_fs >= 36 || (*max_fs >= 30 && is_chapter_label)) && plain_len < 180 {
            1
        } else if *max_fs >= 30 && plain_len < 180 {
            2
        } else {
            0
        };
        blocks.push((heading, *align, trimmed));
    }
    *max_fs = 0;
    *align = None;
}

pub(super) fn group_rtf_blocks_into_chapters(
    blocks: Vec<(u8, Option<&'static str>, String)>,
    book: &mut NormalizedBook,
) {
    let mut cur_title = book.title.clone();
    let mut cur_html = String::new();
    let mut has_lead = false;
    for (heading, align, html) in blocks {
        let align_css = align
            .map(|a| format!(" style=\"text-align: {a};\""))
            .unwrap_or_default();
        if heading == 1 {
            if !cur_html.trim().is_empty() {
                let href = format!("ch{}.xhtml", book.chapters.len());
                book.chapters.push(NormalizedChapter {
                    title: cur_title.clone(),
                    href,
                    body_xhtml: std::mem::take(&mut cur_html),
                });
                has_lead = false;
            }
            cur_title = strip_html_tags(&html);
            cur_html.push_str(&format!("<h1{align_css}>{html}</h1>\n"));
        } else if heading == 2 {
            cur_html.push_str(&format!("<h2{align_css}>{html}</h2>\n"));
        } else if !has_lead && !html.starts_with("<img ") {
            cur_html.push_str(&format!(
                "<p class=\"chapter-lead\"{align_css}>{html}</p>\n"
            ));
            has_lead = true;
        } else {
            cur_html.push_str(&format!("<p{align_css}>{html}</p>\n"));
        }
    }
    if !cur_html.trim().is_empty() {
        let href = format!("ch{}.xhtml", book.chapters.len());
        book.chapters.push(NormalizedChapter {
            title: cur_title,
            href,
            body_xhtml: cur_html,
        });
    }
}
