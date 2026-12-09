pub use crate::kfx_spec::{assert_kfx_firmware_spec, has_format_feature, title_metadata_val};
use kt_core::{
    fs_util::workspace_fixtures_dir,
    model::{ConvertJob, InspectedSource},
    settings::{ComicPanelMode, KindleModel, SeriesTitleFormat, SpreadMode},
};
use kt_engine::{
    books::{ConversionResult, convert, inspect_source},
    images::{decode_cover_to_rgb, encode_cover_thumbnail_from_rgb, encode_opaque_jpeg_rgb},
    ion::IonValue,
    kfx::{
        KfxContainer, KfxMetadataPatch, extract_kfx_comic_to_cbz, patch_kfx_cover,
        patch_kfx_metadata,
    },
};
use serde::Serialize;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize)]
pub struct SweepManifestEntry {
    pub key: String,
    pub kfx: String,
    pub dir: String,
    pub pages: usize,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidecar_dir: Option<String>,
}

pub struct SweepContext {
    pub fixtures_root: PathBuf,
    pub work_root: PathBuf,
    pub export_root: Option<PathBuf>,
    pub manifest: Vec<SweepManifestEntry>,
    cleanup_work_root: bool,
}

impl SweepContext {
    pub fn new(fixtures_root: PathBuf) -> Self {
        let export_root = std::env::var_os("KSC_SWEEP_OUT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        if let Some(ref dir) = export_root {
            fs::create_dir_all(dir).expect("create KSC_SWEEP_OUT");
        }
        let (work_root, cleanup_work_root) = if let Some(ref dir) = export_root {
            (dir.join("work"), false)
        } else {
            (
                std::env::temp_dir().join(format!("kt-adv49-{}", Uuid::new_v4())),
                true,
            )
        };
        fs::create_dir_all(&work_root).expect("create sweep work_root");
        Self {
            fixtures_root,
            work_root,
            export_root,
            manifest: Vec::new(),
            cleanup_work_root,
        }
    }

    pub fn fixture(&self, rel: &str) -> PathBuf {
        let p = self.fixtures_root.join(rel);
        assert!(p.exists(), "missing adversarial fixture: {}", p.display());
        p
    }

    pub fn job_dir(&self, key: &str) -> PathBuf {
        let dir = self.work_root.join(key);
        fs::create_dir_all(&dir).expect("create job dir");
        dir
    }

    pub fn convert_fixture(
        &mut self,
        key: &str,
        source: &Path,
        customize: impl FnOnce(&InspectedSource, &mut ConvertJob),
    ) -> (InspectedSource, ConversionResult, KfxContainer) {
        let folder = self.job_dir(key);
        let inspected = inspect_source(source, &folder)
            .unwrap_or_else(|e| panic!("[{key}] inspect_source failed: {e:#}"));
        let mut job = job_from_inspected(key, source, &inspected);
        customize(&inspected, &mut job);

        let result = convert(&job, &folder, |_, _, _| {})
            .unwrap_or_else(|e| panic!("[{key}] convert failed: {e:#}"));
        assert!(result.validated, "[{key}] conversion did not validate");
        assert!(result.bytes > 256, "[{key}] KFX output suspiciously small");

        let kfx_path = PathBuf::from(&result.output);
        let raw = fs::read(&kfx_path).unwrap_or_else(|e| panic!("[{key}] read KFX failed: {e}"));
        let container = KfxContainer::deserialize(&raw)
            .unwrap_or_else(|e| panic!("[{key}] KFX deserialize failed: {e:#}"));
        assert_kfx_firmware_spec(key, &container);

        let effective_dir = if job.direction.is_empty() {
            inspected.direction.clone()
        } else {
            job.direction.clone()
        };

        let mut exported_kfx = kfx_path.clone();
        let mut sidecar_dir = None;
        if let Some(ref exp) = self.export_root {
            let dst = exp.join(format!("{key}.kfx"));
            fs::copy(&kfx_path, &dst).expect("copy KFX to KSC_SWEEP_OUT");
            exported_kfx = dst;
            let sidecars = folder.join("sidecars");
            if sidecars.is_dir() {
                let dst_sc = exp.join(format!("{key}.sidecars"));
                copy_dir_recursive(&sidecars, &dst_sc);
                sidecar_dir = Some(dst_sc.to_string_lossy().into_owned());
            }
        }

        self.manifest.push(SweepManifestEntry {
            key: key.to_string(),
            kfx: exported_kfx.to_string_lossy().into_owned(),
            dir: effective_dir,
            pages: result.pages,
            title: result.title.clone(),
            sidecar_dir,
        });

        (inspected, result, container)
    }

    pub fn finish(&self) {
        if let Some(ref exp) = self.export_root {
            let manifest_path = exp.join("manifest.json");
            let data = serde_json::to_vec_pretty(&self.manifest).expect("serialize manifest");
            fs::write(&manifest_path, data).expect("write manifest.json");
            emit_lifecycle_artifacts(exp, &self.work_root);
            eprintln!(
                "Wrote {} KFX entries to {}",
                self.manifest.len(),
                manifest_path.display()
            );
        }
    }
}

fn emit_lifecycle_artifacts(exp: &Path, work_root: &Path) {
    let lc_dir = exp.join("lifecycle");
    fs::create_dir_all(&lc_dir).expect("create lifecycle export dir");
    let orig_comic = exp.join("11_color_comic_cb7.kfx");
    if orig_comic.exists() {
        let orig_bytes = fs::read(&orig_comic).expect("read 11_color_comic_cb7.kfx");
        fs::write(lc_dir.join("pdoc_orig.kfx"), &orig_bytes).expect("write pdoc_orig.kfx");

        let patch = KfxMetadataPatch {
            title: Some("Upgraded Saga 01 - Color Comic".into()),
            author: Some("Patched Author".into()),
            series: Some("Upgraded Saga".into()),
            series_index: Some("1".into()),
            asin: Some("B0UPGR0001".into()),
            ..Default::default()
        };
        let upgraded = patch_kfx_metadata(&orig_bytes, &patch).expect("PDOC->EBOK patch");
        assert_eq!(upgraded.meta.cde_content_type, "EBOK");
        assert_eq!(upgraded.meta.asin, "B0UPGR0001");
        fs::write(lc_dir.join("ebok_upgraded.kfx"), &upgraded.bytes)
            .expect("write ebok_upgraded.kfx");

        // In-place cover swap to a distinct emerald-green JPEG cover
        let mut green_img = image::RgbImage::from_pixel(600, 900, image::Rgb([24, 168, 92]));
        for y in 200..700 {
            for x in 100..500 {
                green_img.put_pixel(x, y, image::Rgb([250, 240, 80]));
            }
        }
        let swap_jpg = encode_opaque_jpeg_rgb(&green_img, 88).expect("encode swapped cover");
        let swapped = patch_kfx_cover(&upgraded.bytes, &swap_jpg).expect("patch_kfx_cover");
        fs::write(lc_dir.join("cover_swapped.kfx"), &swapped.bytes)
            .expect("write cover_swapped.kfx");
        if let Ok(rgb) = decode_cover_to_rgb(&swapped.normalized_cover_jpeg)
            && let Ok(thumb) = encode_cover_thumbnail_from_rgb(&rgb, 330, 495, 85)
        {
            fs::write(
                lc_dir.join("thumbnail_B0UPGR0001_EBOK_portrait_swapped.jpg"),
                thumb,
            )
            .expect("write swapped thumb");
        }
    }

    // Reprocess round-trip artifact from 01_western_comic_pdf.kfx preserving its PDOC ID
    let western = exp.join("01_western_comic_pdf.kfx");
    if western.exists() {
        let raw = fs::read(&western).expect("read 01_western_comic_pdf.kfx");
        let parsed = KfxContainer::deserialize(&raw).expect("parse 01_western_comic_pdf.kfx");
        let orig_asin = title_metadata_val(&parsed, "ASIN").unwrap_or("").to_owned();
        let cbz = work_root.join("reprocess_pulled.cbz");
        extract_kfx_comic_to_cbz(&raw, &cbz).expect("extract comic for reprocess");
        let rep_dir = work_root.join("reprocess_out");
        let insp = inspect_source(&cbz, &rep_dir).expect("inspect extracted cbz");
        let mut job = job_from_inspected("01_western_comic_pdf", &cbz, &insp);
        job.asin = orig_asin;
        job.panel_mode = ComicPanelMode::GuidedView;
        job.facing_pages = true;
        let res = convert(&job, &rep_dir, |_, _, _| {}).expect("reconvert pulled comic");
        fs::copy(&res.output, lc_dir.join("reprocessed_comic.kfx"))
            .expect("copy reprocessed_comic.kfx");
    }
}

impl Drop for SweepContext {
    fn drop(&mut self) {
        if self.cleanup_work_root {
            let _ = fs::remove_dir_all(&self.work_root);
        }
    }
}

pub fn find_adversarial_fixtures_root() -> Option<PathBuf> {
    if let Some(env_dir) = std::env::var_os("KINDLE_THING_ADVERSARIAL_FIXTURES") {
        let p = PathBuf::from(env_dir);
        if p.is_dir() {
            return Some(p);
        }
    }
    if let Some(ws) = workspace_fixtures_dir().parent() {
        let direct = ws.join("adversarial-fixtures");
        if direct.is_dir() {
            return Some(direct);
        }
        // In a git worktree, check the main repository root beside `.git`.
        if let Ok(out) = Command::new("git")
            .args(["rev-parse", "--git-common-dir"])
            .current_dir(ws)
            .output()
            && out.status.success()
        {
            let common = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let common_path = if Path::new(&common).is_absolute() {
                PathBuf::from(common)
            } else {
                ws.join(common)
            };
            if let Some(main_repo) = common_path.parent() {
                let candidate = main_repo.join("adversarial-fixtures");
                if candidate.is_dir() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

pub fn job_from_inspected(id: &str, source: &Path, insp: &InspectedSource) -> ConvertJob {
    ConvertJob {
        id: Uuid::new_v5(&Uuid::NAMESPACE_OID, id.as_bytes()).to_string(),
        source: source.to_path_buf(),
        title: insp.title.clone(),
        author: insp.author.clone(),
        series: insp.series.clone(),
        series_index: insp.series_index.clone(),
        series_title_format: SeriesTitleFormat::default(),
        isbn: insp.isbn.clone(),
        asin: insp.asin.clone(),
        description: insp.description.clone(),
        publisher: insp.publisher.clone(),
        pub_date: insp.pub_date.clone(),
        language: insp.language.clone(),
        tags: insp.tags.clone(),
        sort_title: insp.sort_title.clone(),
        author_sort: insp.author_sort.clone(),
        custom_cover: insp.custom_cover.clone(),
        direction: insp.direction.clone(),
        compress: true,
        spread_mode: SpreadMode::default(),
        crop_margins: false,
        slice_webtoons: false,
        rainbow_eraser: false,
        clean_scans: true,
        one_bit_bw: false,
        auto_stitch_spreads: false,
        panel_mode: ComicPanelMode::Off,
        facing_pages: false,
        webtoon_scroll: false,
        hdv_tiles: false,
        thumbnails: true,
        auto_contrast: false,
        kindle_model: KindleModel::ScribeColorsoft,
        pdf_reflow: false,
        pdf_comic: insp.pdf_detected_comic,
        auto_generate_covers: false,
        generate_xray: false,
        generate_wordwise: false,
        ..ConvertJob::default()
    }
}

pub fn has_format_capability(container: &KfxContainer, cap_key: &str) -> bool {
    let Some(md) = container.root_ion(490) else {
        return false;
    };
    let Some(cats) = md.field(491).and_then(IonValue::as_list) else {
        return false;
    };
    let Some(cat) = cats
        .iter()
        .find(|c| c.field(495).and_then(IonValue::as_str) == Some("kindle_capability_metadata"))
    else {
        return false;
    };
    cat.field(258)
        .and_then(IonValue::as_list)
        .is_some_and(|list| {
            list.iter()
                .any(|entry| entry.field(492).and_then(IonValue::as_str) == Some(cap_key))
        })
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create sidecar export dir");
    for entry in fs::read_dir(src).expect("read sidecar dir").flatten() {
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        if sp.is_dir() {
            copy_dir_recursive(&sp, &dp);
        } else {
            fs::copy(&sp, &dp).expect("copy sidecar file");
        }
    }
}
