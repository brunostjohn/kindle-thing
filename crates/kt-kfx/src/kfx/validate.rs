use super::{KfxContainer, SID_RAW_MEDIA, ValidationSummary};
use anyhow::{Result, bail};
use kt_ion::IonValue;
use kt_media::images::{PreparedPage, sha256_hex};
use std::{fs, path::Path};

pub fn validate_comic(
    output: &Path,
    pages: &[PreparedPage],
    title: &str,
    direction: &str,
) -> Result<ValidationSummary> {
    let data = fs::read(output)?;
    let container = KfxContainer::deserialize(&data)?;

    let reading_orders = container
        .root_ion(258)
        .and_then(|m| m.field(169))
        .and_then(IonValue::as_list)
        .ok_or_else(|| anyhow::anyhow!("KFX reading order is missing."))?;
    let section_list = reading_orders
        .first()
        .and_then(|ro| ro.field(170))
        .and_then(IonValue::as_list)
        .ok_or_else(|| anyhow::anyhow!("KFX section list is missing."))?;
    /// Collect primary page image `$175` resource SIDs from a comic `$259` storyline in exact
    /// reading order (handling single `scale_fit` pages, 2-child `$438 facing_page` spreads,
    /// and 1-child `$656` connected DPS spreads, while skipping `$439 zoom_target` overlays).
    fn collect_story_page_resources(node: &IonValue, out: &mut Vec<u32>) {
        if node.field(159).and_then(IonValue::as_symbol) == Some(439) {
            return;
        }
        if node.field(159).and_then(IonValue::as_symbol) == Some(271)
            && let Some(res_sid) = node.field(175).and_then(IonValue::as_symbol)
        {
            out.push(res_sid);
            return;
        }
        if let Some(children) = node.field(146).and_then(IonValue::as_list) {
            for child in children {
                collect_story_page_resources(child, out);
            }
        }
    }

    let mut actual_res_sids: Vec<u32> = Vec::with_capacity(pages.len());
    for section_sym in section_list {
        let section_sid = section_sym
            .as_symbol()
            .ok_or_else(|| anyhow::anyhow!("Invalid section symbol"))?;
        let section = container
            .entity_ion(260, section_sid)
            .ok_or_else(|| anyhow::anyhow!("Missing section entity"))?;
        let story_sid = section
            .field(141)
            .and_then(IonValue::as_list)
            .and_then(|l| l.first())
            .and_then(|p| p.field(176))
            .and_then(IonValue::as_symbol)
            .ok_or_else(|| anyhow::anyhow!("Missing storyline reference"))?;
        let story = container
            .entity_ion(259, story_sid)
            .ok_or_else(|| anyhow::anyhow!("Missing storyline entity"))?;
        collect_story_page_resources(story, &mut actual_res_sids);
    }

    if actual_res_sids.len() != pages.len() {
        bail!("The converted page count does not match the source.");
    }

    for (res_sid, expected) in actual_res_sids.into_iter().zip(pages.iter()) {
        let resource = container
            .entity_ion(164, res_sid)
            .ok_or_else(|| anyhow::anyhow!("Missing external_resource entity"))?;
        let loc = resource
            .field(165)
            .and_then(IonValue::as_str)
            .ok_or_else(|| anyhow::anyhow!("Missing resource location"))?;
        let raw_sid = container
            .symtab
            .lookup(loc)
            .ok_or_else(|| anyhow::anyhow!("Unknown raw media symbol {loc}"))?;
        let raw = container
            .entity_raw(SID_RAW_MEDIA, raw_sid)
            .ok_or_else(|| anyhow::anyhow!("Missing raw media entity"))?;
        let expected_bytes = expected.blob.read_bytes()?;
        if raw != expected_bytes.as_slice() {
            bail!("A converted page is missing or out of order.");
        }
        let expected_fmt = if expected.format == "png" { 284 } else { 285 };
        if resource.field(161).and_then(IonValue::as_symbol) != Some(expected_fmt) {
            bail!("A converted page format did not match.");
        }
        let w = resource.field(422).and_then(IonValue::as_i64).unwrap_or(0) as u32;
        let h = resource.field(423).and_then(IonValue::as_i64).unwrap_or(0) as u32;
        if (w, h) != (expected.width, expected.height) {
            bail!("A converted page changed dimensions.");
        }
    }

    let meta = container.extract_metadata();
    if meta.title != title || meta.cde_content_type != "PDOC" {
        bail!("The converted book metadata is incorrect.");
    }
    let expected_dir = if direction == "rtl" { 375 } else { 376 };
    let actual_dir = container
        .root_ion(538)
        .and_then(|d| d.field(192))
        .and_then(IonValue::as_symbol);
    if actual_dir != Some(expected_dir) {
        bail!("The converted reading direction is incorrect.");
    }

    Ok(ValidationSummary {
        content_hash: sha256_hex(&data),
        bytes: data.len() as u64,
        pages: pages.len(),
    })
}
