use super::builder::EpubBuilder;
use super::style_key::StyleKey;
use super::types::{ChapterSection, DraftChapter, StoryItem};
use crate::epub_rich::RichCssProps;
use crate::kfx_extras::{IllustratedTrigger, gradient_fallback_argb};
use kt_kvg::KvgDrawing;
use std::collections::BTreeSet;

pub(super) struct FinalizeState<'a, 'b> {
    pub(super) doc_path: &'a str,
    pub(super) builder: &'a mut EpubBuilder<'b>,
    pub(super) path_remap: &'a [usize],
    pub(super) used_resources: BTreeSet<String>,
    pub(super) illustrated_triggers: Vec<IllustratedTrigger>,
    pub(super) pending_illustrated_bg: Option<(String, u32, u32)>,
    pub(super) first_eid: Option<i64>,
    pub(super) pending_ids: Vec<String>,
}

/// On Kindle KRF4 hardware, placing `$479 background_image` on the same `$270` container as
/// borders (`$83..$97`) or `box-shadow` (`$496`) causes the renderer to suppress those frame
/// decorations, and `$479` does not clip to `$459..$462` border-radius. Splitting into Outer
/// (flush square borders/shadow) -> Inner (`$479` opaque JPEG) keeps borders and drop shadows
/// cleanly framed around the gradient with zero corner overhang or black PNG artifacts.
pub(super) fn needs_bg_image_frame_split(style: &StyleKey) -> bool {
    if style.is_inline {
        return false;
    }
    style.rich.as_deref().is_some_and(|r| {
        r.bg_image_res.is_some()
            && (r.border_all.is_some()
                || r.border_top.is_some()
                || r.border_left.is_some()
                || r.border_bottom.is_some()
                || r.border_right.is_some()
                || r.box_shadow.is_some())
    })
}

pub(super) fn split_bg_frame_style(mut inner: StyleKey) -> (StyleKey, StyleKey) {
    let mut outer = StyleKey {
        margin_top_milli: inner.margin_top_milli,
        margin_bottom_milli: inner.margin_bottom_milli,
        margin_left_pct_x10: inner.margin_left_pct_x10,
        margin_right_pct_x10: inner.margin_right_pct_x10,
        width_pct: inner.width_pct,
        keep_with_next: inner.keep_with_next,
        ..Default::default()
    };
    inner.margin_top_milli = 0;
    inner.margin_bottom_milli = 0;
    inner.margin_left_pct_x10 = 0;
    inner.margin_right_pct_x10 = 0;
    inner.width_pct = 0;
    inner.keep_with_next = false;

    if let Some(ir) = inner.rich.as_deref_mut() {
        // KRF4 `$479 background_image` renders as an unclipped rectangle; omit border-radius on
        // both inner `$479` and its immediate outer frame so borders/shadows stay flush with the
        // image corners instead of curving away from a square JPEG.
        ir.border_radius_pt_x10 = None;
        let mut or = RichCssProps {
            border_all: ir.border_all.take(),
            border_top: ir.border_top.take(),
            border_left: ir.border_left.take(),
            border_bottom: ir.border_bottom.take(),
            border_right: ir.border_right.take(),
            box_shadow: ir.box_shadow.take(),
            break_before: ir.break_before.take(),
            break_after: ir.break_after.take(),
            break_inside: ir.break_inside.take(),
            keep_lines_together: ir.keep_lines_together.take(),
            float_sid: ir.float_sid.take(),
            clear_sid: ir.clear_sid.take(),
            direction_sid: ir.direction_sid,
            writing_mode_sid: ir.writing_mode_sid,
            ..Default::default()
        };
        if or.box_shadow.is_some() {
            // Give shadowed outer wrappers a faint 3% alpha fill matching the gradient/background
            // tone so Kindle KRF4 always paints the outer geometry and casts `$496`.
            let fallback = ir
                .bg_gradient
                .as_ref()
                .map(gradient_fallback_argb)
                .or(ir.bg_color)
                .unwrap_or(0xFF00_0000);
            or.bg_color = Some((fallback & 0x00FF_FFFF) | 0x0800_0000);
        }
        ir.bg_color = None;
        outer.rich = Some(Box::new(or));
    }

    (outer, inner)
}

impl<'a, 'b> FinalizeState<'a, 'b> {
    pub(super) fn resolve_style_backgrounds(&mut self, style: &mut StyleKey) {
        if style.is_inline {
            return;
        }
        let Some(r) = style.rich.as_deref_mut() else {
            return;
        };
        if let Some(ref grad) = r.bg_gradient {
            if let Some(grad_name) = self.builder.register_native_gradient(grad) {
                r.bg_gradient_name = Some(grad_name);
                r.bg_image_res = None;
            } else if let Some(res_name) = self.builder.register_gradient_image(grad) {
                self.used_resources.insert(res_name.clone());
                r.bg_image_res = Some(res_name);
            }
        } else if let Some(ref zip_path) = r.background_image_href
            && let Some((res_name, _, _)) = self.builder.image_by_path.get(zip_path).cloned()
        {
            self.used_resources.insert(res_name.clone());
            r.bg_image_res = Some(res_name);
        }
    }

    pub(super) fn record_eid(&mut self, eid: i64, local_id: Option<&str>) {
        if self.first_eid.is_none() {
            self.first_eid = Some(eid);
        }
        if let Some((res_name, width, height)) = self.pending_illustrated_bg.take() {
            self.used_resources.insert(res_name.clone());
            self.illustrated_triggers.push(IllustratedTrigger {
                anchor_eid: eid,
                res_name,
                width,
                height,
            });
        }
        for pid in self.pending_ids.drain(..) {
            self.builder.insert_frag_target(self.doc_path, pid, eid);
        }
        if let Some(id) = local_id
            && !id.is_empty()
        {
            self.builder
                .insert_frag_target(self.doc_path, id.to_owned(), eid);
        }
    }

    pub(super) fn remap_drawing(&self, drawing: &mut KvgDrawing) {
        for sh in &mut drawing.shapes {
            sh.path_index = self.path_remap[sh.path_index];
        }
    }
}

pub(super) fn finalize_draft_chapter(
    idx: usize,
    draft: DraftChapter,
    builder: &mut EpubBuilder<'_>,
    cover_zip_path: Option<&str>,
    cover_res_name: Option<&str>,
    cover_template_eid: Option<i64>,
    using_override_cover: bool,
) {
    let done = idx + 1;
    for spec in draft.font_specs {
        builder.push_font_spec(spec);
    }
    builder.has_vertical_writing |= draft.has_vertical_writing;
    builder.has_horizontal_writing |= draft.has_horizontal_writing;
    builder.has_mathml |= draft.has_mathml;
    builder.has_ruby |= draft.has_ruby;
    builder.has_footnotes |= draft.has_footnotes;

    let path_remap: Vec<usize> = draft
        .local_paths
        .paths
        .into_iter()
        .map(|p| builder.path_bundle.push_path(p))
        .collect();

    let mut items = Vec::with_capacity(draft.items.len());
    let (used_resources, illustrated_triggers, first_eid) = {
        let mut fstate = FinalizeState {
            doc_path: &draft.doc_path,
            builder,
            path_remap: &path_remap,
            used_resources: BTreeSet::new(),
            illustrated_triggers: Vec::new(),
            pending_illustrated_bg: None,
            first_eid: None,
            pending_ids: Vec::new(),
        };
        fstate.finalize_items(draft.items, &mut items);
        (
            fstate.used_resources,
            fstate.illustrated_triggers,
            fstate.first_eid,
        )
    };

    let plain_text = draft.plain_text_buf;
    let ch_title = draft
        .chapter_heading
        .unwrap_or_else(|| format!("Chapter {done}"));

    // Skip duplicate cover-only spine page if we already emitted a dedicated cover section
    // (including when a custom/auto-generated cover replaced the EPUB's original cover image).
    let is_orig_cover_image = |res_name: &str| {
        cover_zip_path.is_some_and(|cov| {
            builder
                .image_by_path
                .get(cov)
                .is_some_and(|(r, _, _)| r == res_name)
        })
    };
    if idx == 0
        && cover_res_name.is_some()
        && items.len() == 1
        && let StoryItem::Image { res_name, .. } = &items[0]
        && (Some(res_name.as_str()) == cover_res_name
            || (using_override_cover && is_orig_cover_image(res_name)))
    {
        if let Some(cov_eid) = cover_template_eid {
            builder.insert_doc_target(&draft.doc_path, cov_eid, true);
        }
        return;
    }

    if items.is_empty() {
        return;
    }

    if !plain_text.trim().is_empty() {
        builder.chapter_plain_texts.push((ch_title, plain_text));
    }

    let tpl_eid = builder.alloc_eid();
    let target_eid = first_eid.unwrap_or(tpl_eid);
    builder.insert_doc_target(&draft.doc_path, target_eid, false);

    let sec_idx = builder.sections.len();
    if !illustrated_triggers.is_empty() {
        builder.has_illustrated_layout = true;
    }
    builder.sections.push(ChapterSection {
        sec_name: format!("c{sec_idx}"),
        story_name: format!("l{sec_idx}"),
        template_eid: tpl_eid,
        cover_dims: None,
        items,
        used_resources,
        illustrated_triggers,
        body_writing_mode_sid: draft.body_writing_mode_sid,
    });
}
