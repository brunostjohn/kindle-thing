//! `ComicInfo.xml` tag updates and `<Pages>` index remapping for split CBZ volumes.

fn replace_or_insert_xml_tag(xml: &str, tag: &str, value: &str) -> String {
    let prefix = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut search_from = 0usize;
    while let Some(rel) = xml[search_from..].find(&prefix) {
        let start = search_from + rel;
        let after_name = start + prefix.len();
        let next_byte = xml.as_bytes().get(after_name).copied();
        if matches!(next_byte, Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n'))
            && let Some(gt_rel) = xml[after_name..].find('>')
        {
            let open_end = after_name + gt_rel + 1;
            if xml[after_name..open_end - 1].trim_end().ends_with('/') {
                let mut out = String::with_capacity(xml.len() + value.len() + tag.len() + 6);
                out.push_str(&xml[..start]);
                out.push_str(&format!("<{tag}>{value}</{tag}>"));
                out.push_str(&xml[open_end..]);
                return out;
            }
            if let Some(close_rel) = xml[open_end..].find(&close) {
                let end = open_end + close_rel + close.len();
                let mut out = String::with_capacity(xml.len() + value.len());
                out.push_str(&xml[..start]);
                out.push_str(&format!("<{tag}>{value}</{tag}>"));
                out.push_str(&xml[end..]);
                return out;
            }
        }
        search_from = after_name;
    }

    if let Some(close_root) = xml.rfind("</ComicInfo>") {
        let mut out = String::with_capacity(xml.len() + tag.len() * 2 + value.len() + 12);
        out.push_str(&xml[..close_root]);
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("  <{tag}>{value}</{tag}>\n"));
        out.push_str(&xml[close_root..]);
        return out;
    }

    if let Some(root_start) = xml.find("<ComicInfo")
        && let Some(gt_rel) = xml[root_start..].find('>')
        && xml[root_start..root_start + gt_rel]
            .trim_end()
            .ends_with('/')
    {
        let open_end = root_start + gt_rel;
        let slash_pos = xml[root_start..open_end]
            .rfind('/')
            .map(|r| root_start + r)
            .unwrap_or(open_end);
        let mut out = String::with_capacity(xml.len() + tag.len() * 2 + value.len() + 32);
        out.push_str(&xml[..slash_pos]);
        out.push_str(&format!(">\n  <{tag}>{value}</{tag}>\n</ComicInfo>"));
        out.push_str(&xml[open_end + 1..]);
        return out;
    }

    xml.to_owned()
}

fn remap_comic_info_pages(xml: &str, src_start: usize, page_count: usize) -> String {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return xml.to_owned();
    };
    let Some(pages_node) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("Pages"))
    else {
        return xml.to_owned();
    };
    let src_end = src_start.saturating_add(page_count);
    let mut remapped_pages = String::new();
    for child in pages_node
        .children()
        .filter(|c| c.is_element() && c.tag_name().name().eq_ignore_ascii_case("Page"))
    {
        let Some(img_idx) = child
            .attribute("Image")
            .and_then(|v| v.trim().parse::<usize>().ok())
        else {
            continue;
        };
        if img_idx < src_start || img_idx >= src_end {
            continue;
        }
        let new_idx = img_idx - src_start;
        remapped_pages.push_str("    <Page Image=\"");
        remapped_pages.push_str(&new_idx.to_string());
        remapped_pages.push('"');
        for attr in child.attributes() {
            if attr.name() == "Image" {
                continue;
            }
            remapped_pages.push(' ');
            remapped_pages.push_str(attr.name());
            remapped_pages.push_str("=\"");
            for ch in attr.value().chars() {
                match ch {
                    '&' => remapped_pages.push_str("&amp;"),
                    '<' => remapped_pages.push_str("&lt;"),
                    '>' => remapped_pages.push_str("&gt;"),
                    '"' => remapped_pages.push_str("&quot;"),
                    _ => remapped_pages.push(ch),
                }
            }
            remapped_pages.push('"');
        }
        remapped_pages.push_str(" />\n");
    }
    let range = pages_node.range();
    let mut out = String::with_capacity(xml.len());
    out.push_str(&xml[..range.start]);
    if !remapped_pages.is_empty() {
        out.push_str("<Pages>\n");
        out.push_str(&remapped_pages);
        out.push_str("  </Pages>");
    }
    out.push_str(&xml[range.end..]);
    out
}

pub(super) fn update_comic_info_xml(
    raw_xml: &str,
    part_idx: usize,
    total_parts: usize,
    src_start: usize,
    page_count: usize,
) -> String {
    let idx_str = part_idx.to_string();
    let count_str = total_parts.to_string();
    let pages_str = page_count.to_string();
    let remapped = remap_comic_info_pages(raw_xml, src_start, page_count);
    let with_number = replace_or_insert_xml_tag(&remapped, "Number", &idx_str);
    let with_count = replace_or_insert_xml_tag(&with_number, "Count", &count_str);
    replace_or_insert_xml_tag(&with_count, "PageCount", &pages_str)
}
