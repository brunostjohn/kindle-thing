use super::rtf_state::{
    RtfDest, RtfParaBuf, RtfState, flush_rtf_para, group_rtf_blocks_into_chapters, push_rtf_char,
};
use crate::doc_formats::{
    MAX_EMBEDDED_IMAGE_BYTES, MAX_EMBEDDED_IMAGES, NormalizedBook, NormalizedFootnote,
    NormalizedImage, sniff_image_mime_and_ext, win1252_byte_to_char,
};
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub fn parse_rtf_file(path: &Path, fallback_title: &str) -> Result<NormalizedBook> {
    let raw = fs::read(path).with_context(|| format!("Couldn't read {}", path.display()))?;
    parse_rtf_bytes(&raw, fallback_title)
}

pub fn parse_rtf_bytes(raw: &[u8], fallback_title: &str) -> Result<NormalizedBook> {
    let mut book = NormalizedBook {
        title: fallback_title.to_owned(),
        language: "en".into(),
        ..Default::default()
    };

    let mut stack: Vec<RtfState> = Vec::new();
    let mut state = RtfState::default();
    let mut info_buf = String::new();
    let mut pict_hex = String::new();
    let mut pict_valid = false;

    let mut cur_para = RtfParaBuf::default();
    let mut cur_para_max_fs = 0u16;
    let mut cur_para_align: Option<&'static str> = None;
    let mut fn_buf = String::new();

    // (heading_lvl 0=p, align, html)
    let mut blocks: Vec<(u8, Option<&'static str>, String)> = Vec::new();

    let mut i = 0usize;
    let mut pending_star = false;

    while i < raw.len() {
        let b = raw[i];
        match b {
            b'{' => {
                stack.push(state.clone());
                pending_star = false;
                i += 1;
            }
            b'}' => {
                // Finalize special destinations on closing brace
                match state.dest {
                    RtfDest::InfoTitle => {
                        let t = info_buf.trim().to_owned();
                        if !t.is_empty() {
                            book.title = t;
                        }
                        info_buf.clear();
                    }
                    RtfDest::InfoAuthor => {
                        let a = info_buf.trim().to_owned();
                        if !a.is_empty() && !book.authors.contains(&a) {
                            book.authors.push(a);
                        }
                        info_buf.clear();
                    }
                    RtfDest::InfoSubject => {
                        let d = info_buf.trim().to_owned();
                        if !d.is_empty() {
                            book.description = Some(d);
                        }
                        info_buf.clear();
                    }
                    RtfDest::Footnote => {
                        let ftext = fn_buf.trim().to_owned();
                        fn_buf.clear();
                        if !ftext.is_empty() {
                            let id = format!("rtf_fn_{}", book.footnotes.len() + 1);
                            let num = book.footnotes.len() + 1;
                            book.footnotes.push(NormalizedFootnote {
                                id: id.clone(),
                                body_xhtml: format!("<p><strong>{num}.</strong> {ftext}</p>"),
                            });
                            cur_para.push_raw_html(&format!(
                                "<a epub:type=\"noteref\" href=\"notes.xhtml#{id}\"><sup>{num}</sup></a>"
                            ));
                        }
                    }
                    RtfDest::Pict => {
                        if pict_valid
                            && !pict_hex.is_empty()
                            && book.images.len() < MAX_EMBEDDED_IMAGES
                            && let Ok(img_bytes) = hex::decode(&pict_hex)
                            && img_bytes.len() as u64 <= MAX_EMBEDDED_IMAGE_BYTES
                            && let Some((mime, ext)) = sniff_image_mime_and_ext(&img_bytes)
                        {
                            let href = format!("images/rtf_{}.{ext}", book.images.len());
                            book.images.push(NormalizedImage {
                                href: href.clone(),
                                mime: mime.to_owned(),
                                bytes: img_bytes,
                            });
                            cur_para.push_raw_html(&format!("<img src=\"{href}\" alt=\"\"/>"));
                        }
                        pict_hex.clear();
                        pict_valid = false;
                    }
                    _ => {}
                }
                if let Some(prev) = stack.pop() {
                    state = prev;
                }
                pending_star = false;
                i += 1;
            }
            b'\r' | b'\n' => {
                i += 1;
            }
            b'\\' => {
                i += 1;
                if i >= raw.len() {
                    break;
                }
                let next = raw[i];
                match next {
                    b'\\' | b'{' | b'}' => {
                        push_rtf_char(
                            next as char,
                            &state,
                            &mut info_buf,
                            &mut fn_buf,
                            &mut cur_para,
                            &mut cur_para_max_fs,
                        );
                        i += 1;
                    }
                    b'*' => {
                        pending_star = true;
                        i += 1;
                    }
                    b'~' => {
                        push_rtf_char(
                            '\u{00A0}',
                            &state,
                            &mut info_buf,
                            &mut fn_buf,
                            &mut cur_para,
                            &mut cur_para_max_fs,
                        );
                        i += 1;
                    }
                    b'-' | b'_' => {
                        push_rtf_char(
                            '-',
                            &state,
                            &mut info_buf,
                            &mut fn_buf,
                            &mut cur_para,
                            &mut cur_para_max_fs,
                        );
                        i += 1;
                    }
                    b'\'' if i + 2 < raw.len() => {
                        let hex_pair = &raw[i + 1..i + 3];
                        if let Ok(s) = std::str::from_utf8(hex_pair)
                            && let Ok(byte_val) = u8::from_str_radix(s, 16)
                        {
                            let ch = win1252_byte_to_char(byte_val);
                            push_rtf_char(
                                ch,
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            );
                        }
                        i += 3;
                    }
                    c if c.is_ascii_alphabetic() => {
                        let start = i;
                        while i < raw.len() && raw[i].is_ascii_alphabetic() {
                            i += 1;
                        }
                        let word = std::str::from_utf8(&raw[start..i]).unwrap_or("");
                        let mut sign = 1i32;
                        if i < raw.len() && raw[i] == b'-' {
                            sign = -1;
                            i += 1;
                        }
                        let num_start = i;
                        while i < raw.len() && raw[i].is_ascii_digit() {
                            i += 1;
                        }
                        let param: Option<i32> = if i > num_start {
                            std::str::from_utf8(&raw[num_start..i])
                                .ok()
                                .and_then(|s| s.parse::<i32>().ok())
                                .map(|n| n * sign)
                        } else {
                            None
                        };
                        if i < raw.len() && raw[i] == b' ' {
                            i += 1;
                        }

                        // Handle destinations first
                        if pending_star {
                            pending_star = false;
                            if word == "footnote" {
                                state.dest = RtfDest::Footnote;
                                state.skip_group = false;
                                fn_buf.clear();
                                continue;
                            }
                            state.skip_group = true;
                            continue;
                        }

                        if state.skip_group {
                            continue;
                        }

                        match word {
                            "fonttbl" | "colortbl" | "stylesheet" | "header" | "footer"
                            | "headerl" | "headerr" | "footerl" | "footerr" | "listtable"
                            | "listoverridetable" | "generator" | "revtbl" | "rsidtbl"
                            | "fldinst" | "mmathPr" => {
                                state.skip_group = true;
                            }
                            "info" => state.dest = RtfDest::Info,
                            "title" if state.dest == RtfDest::Info => {
                                state.dest = RtfDest::InfoTitle;
                                info_buf.clear();
                            }
                            "author" if state.dest == RtfDest::Info => {
                                state.dest = RtfDest::InfoAuthor;
                                info_buf.clear();
                            }
                            "subject" if state.dest == RtfDest::Info => {
                                state.dest = RtfDest::InfoSubject;
                                info_buf.clear();
                            }
                            "footnote" => {
                                state.dest = RtfDest::Footnote;
                                fn_buf.clear();
                            }
                            "pict" => {
                                state.dest = RtfDest::Pict;
                                pict_hex.clear();
                                pict_valid = false;
                            }
                            "pngblip" | "jpegblip" if state.dest == RtfDest::Pict => {
                                pict_valid = true;
                            }
                            "b" => state.bold = param != Some(0),
                            "i" => state.italic = param != Some(0),
                            "ul" => state.underline = param != Some(0),
                            "ulnone" => state.underline = false,
                            "strike" => state.strike = param != Some(0),
                            "scaps" => state.small_caps = param != Some(0),
                            "super" => {
                                state.sup = true;
                                state.sub = false;
                            }
                            "sub" => {
                                state.sub = true;
                                state.sup = false;
                            }
                            "nosupersub" => {
                                state.sup = false;
                                state.sub = false;
                            }
                            "plain" => {
                                state.bold = false;
                                state.italic = false;
                                state.underline = false;
                                state.strike = false;
                                state.small_caps = false;
                                state.sup = false;
                                state.sub = false;
                                state.font_size_hp = 24;
                            }
                            "pard" => {
                                state.align = None;
                            }
                            "qc" => {
                                state.align = Some("center");
                                cur_para_align = Some("center");
                            }
                            "qr" => {
                                state.align = Some("right");
                                cur_para_align = Some("right");
                            }
                            "qj" => {
                                state.align = Some("justify");
                                cur_para_align = Some("justify");
                            }
                            "ql" => {
                                state.align = None;
                                cur_para_align = None;
                            }
                            "fs" => {
                                if let Some(p) = param
                                    && p > 0
                                {
                                    state.font_size_hp = p as u16;
                                }
                            }
                            "uc" => {
                                if let Some(p) = param
                                    && p >= 0
                                {
                                    state.uc_skip = p as usize;
                                }
                            }
                            "u" => {
                                if let Some(code) = param {
                                    let u16_val = if code < 0 {
                                        (code + 65536) as u32
                                    } else {
                                        code as u32
                                    };
                                    if let Some(ch) = char::from_u32(u16_val) {
                                        push_rtf_char(
                                            ch,
                                            &state,
                                            &mut info_buf,
                                            &mut fn_buf,
                                            &mut cur_para,
                                            &mut cur_para_max_fs,
                                        );
                                    }
                                    // Skip uc_skip replacement bytes/escapes
                                    for _ in 0..state.uc_skip {
                                        if i >= raw.len() {
                                            break;
                                        }
                                        if raw[i] == b'\\' && raw.get(i + 1) == Some(&b'\'') {
                                            i = (i + 4).min(raw.len());
                                        } else if raw[i] != b'{' && raw[i] != b'}' {
                                            i += 1;
                                        } else {
                                            break;
                                        }
                                    }
                                }
                            }
                            "par" if state.dest == RtfDest::Body => {
                                flush_rtf_para(
                                    &mut cur_para,
                                    &mut cur_para_max_fs,
                                    &mut cur_para_align,
                                    &mut blocks,
                                );
                            }
                            "line" if state.dest == RtfDest::Body => {
                                cur_para.push_raw_html("<br/>")
                            }
                            "tab" => push_rtf_char(
                                ' ',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            "emdash" => push_rtf_char(
                                '\u{2014}',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            "endash" => push_rtf_char(
                                '\u{2013}',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            "lquote" => push_rtf_char(
                                '\u{2018}',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            "rquote" => push_rtf_char(
                                '\u{2019}',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            "ldblquote" => push_rtf_char(
                                '\u{201C}',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            "rdblquote" => push_rtf_char(
                                '\u{201D}',
                                &state,
                                &mut info_buf,
                                &mut fn_buf,
                                &mut cur_para,
                                &mut cur_para_max_fs,
                            ),
                            _ => {}
                        }
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
            other => {
                if !state.skip_group {
                    if state.dest == RtfDest::Pict {
                        if pict_valid && other.is_ascii_hexdigit() {
                            pict_hex.push(other as char);
                        }
                    } else {
                        let ch = win1252_byte_to_char(other);
                        push_rtf_char(
                            ch,
                            &state,
                            &mut info_buf,
                            &mut fn_buf,
                            &mut cur_para,
                            &mut cur_para_max_fs,
                        );
                    }
                }
                i += 1;
            }
        }
    }
    flush_rtf_para(
        &mut cur_para,
        &mut cur_para_max_fs,
        &mut cur_para_align,
        &mut blocks,
    );

    group_rtf_blocks_into_chapters(blocks, &mut book);
    Ok(book)
}
