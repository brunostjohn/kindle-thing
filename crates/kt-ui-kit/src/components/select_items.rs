use gpui_kit::{
    component::{ActiveTheme as _, select::SelectItem},
    *,
};
use kt_core::settings::KindleModel;
use kt_epub::typography::ReadingPreset;

/// Dropdown item for choosing a global `KindleModel` in Settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsKindleModelItem {
    pub model: KindleModel,
}

impl SettingsKindleModelItem {
    pub fn all() -> Vec<Self> {
        KindleModel::all()
            .iter()
            .copied()
            .map(|model| Self { model })
            .collect()
    }
}

impl SelectItem for SettingsKindleModelItem {
    type Value = KindleModel;

    fn title(&self) -> SharedString {
        SharedString::from(self.model.label())
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let detail = if self.model == KindleModel::Auto {
            "Detected".to_owned()
        } else {
            let (w, h) = self.model.dimensions();
            format!("{w}×{h}")
        };
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(self.model.label()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted)
                    .child(detail),
            )
    }

    fn value(&self) -> &Self::Value {
        &self.model
    }
}

/// Dropdown item for choosing an optional per-book `KindleModel` override (`None` = global default).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverrideKindleModelItem {
    pub model: Option<KindleModel>,
}

impl OverrideKindleModelItem {
    pub fn all() -> Vec<Self> {
        let mut items = Vec::with_capacity(KindleModel::all().len());
        items.push(Self { model: None });
        for &model in KindleModel::all() {
            if model != KindleModel::Auto {
                items.push(Self { model: Some(model) });
            }
        }
        items
    }
}

impl SelectItem for OverrideKindleModelItem {
    type Value = Option<KindleModel>;

    fn title(&self) -> SharedString {
        match self.model {
            None => SharedString::from("Global default"),
            Some(m) => SharedString::from(m.label()),
        }
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let (label, detail) = match self.model {
            None => ("Global default", "Inherit".to_owned()),
            Some(m) => {
                let (w, h) = m.dimensions();
                (m.label(), format!("{w}×{h}"))
            }
        };
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted)
                    .child(detail),
            )
    }

    fn value(&self) -> &Self::Value {
        &self.model
    }
}

/// Dropdown item for choosing a `ReadingPreset` starting template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadingPresetItem {
    pub preset: ReadingPreset,
}

impl ReadingPresetItem {
    pub fn all() -> Vec<Self> {
        ReadingPreset::all()
            .iter()
            .copied()
            .map(|preset| Self { preset })
            .collect()
    }
}

impl SelectItem for ReadingPresetItem {
    type Value = ReadingPreset;

    fn title(&self) -> SharedString {
        SharedString::from(self.preset.label())
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_0p5()
            .py_0p5()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .truncate()
                    .child(self.preset.label()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .truncate()
                    .child(self.preset.description()),
            )
    }

    fn value(&self) -> &Self::Value {
        &self.preset
    }
}

/// Built-in catalog of book languages `(iso_code, flag_emoji, display_name)`.
const BUILTIN_LANGUAGES: &[(&str, &str, &str)] = &[
    ("en", "🇺🇸", "English"),
    ("en-GB", "🇬🇧", "English (UK)"),
    ("ja", "🇯🇵", "Japanese"),
    ("fr", "🇫🇷", "French"),
    ("de", "🇩🇪", "German"),
    ("es", "🇪🇸", "Spanish"),
    ("it", "🇮🇹", "Italian"),
    ("pt", "🇵🇹", "Portuguese"),
    ("pt-BR", "🇧🇷", "Portuguese (Brazil)"),
    ("zh", "🇨🇳", "Chinese (Simplified)"),
    ("zh-TW", "🇹🇼", "Chinese (Traditional)"),
    ("ko", "🇰🇷", "Korean"),
    ("ru", "🇷🇺", "Russian"),
    ("nl", "🇳🇱", "Dutch"),
    ("pl", "🇵🇱", "Polish"),
    ("sv", "🇸🇪", "Swedish"),
    ("no", "🇳🇴", "Norwegian"),
    ("da", "🇩🇰", "Danish"),
    ("fi", "🇫🇮", "Finnish"),
    ("tr", "🇹🇷", "Turkish"),
    ("ar", "🇸🇦", "Arabic"),
    ("he", "🇮🇱", "Hebrew"),
    ("hi", "🇮🇳", "Hindi"),
    ("el", "🇬🇷", "Greek"),
    ("cs", "🇨🇿", "Czech"),
    ("uk", "🇺🇦", "Ukrainian"),
    ("vi", "🇻🇳", "Vietnamese"),
    ("th", "🇹🇭", "Thai"),
    ("id", "🇮🇩", "Indonesian"),
    ("ro", "🇷🇴", "Romanian"),
    ("hu", "🇭🇺", "Hungarian"),
    ("ca", "🇪🇸", "Catalan"),
    ("la", "🏛️", "Latin"),
];

/// Normalize common EPUB/ISO-639-2/BCP-47 language tags to match the dropdown catalog when possible.
pub fn canonical_language_code(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = trimmed.replace('_', "-");
    let lower = normalized.to_ascii_lowercase();
    match lower.as_str() {
        "en" | "en-us" | "eng" => "en".to_owned(),
        "en-gb" | "en-uk" => "en-GB".to_owned(),
        "ja" | "jp" | "jpn" | "ja-jp" => "ja".to_owned(),
        "fr" | "fra" | "fre" | "fr-fr" => "fr".to_owned(),
        "de" | "deu" | "ger" | "de-de" => "de".to_owned(),
        "es" | "spa" | "es-es" => "es".to_owned(),
        "it" | "ita" | "it-it" => "it".to_owned(),
        "pt" | "por" | "pt-pt" => "pt".to_owned(),
        "pt-br" => "pt-BR".to_owned(),
        "zh" | "zho" | "chi" | "zh-cn" | "zh-hans" => "zh".to_owned(),
        "zh-tw" | "zh-hk" | "zh-hant" => "zh-TW".to_owned(),
        "ko" | "kor" | "ko-kr" => "ko".to_owned(),
        "ru" | "rus" | "ru-ru" => "ru".to_owned(),
        "nl" | "nld" | "dut" | "nl-nl" => "nl".to_owned(),
        "pl" | "pol" | "pl-pl" => "pl".to_owned(),
        "sv" | "swe" | "sv-se" => "sv".to_owned(),
        "no" | "nor" | "nb" | "nn" | "nb-no" => "no".to_owned(),
        "da" | "dan" | "da-dk" => "da".to_owned(),
        "fi" | "fin" | "fi-fi" => "fi".to_owned(),
        "tr" | "tur" | "tr-tr" => "tr".to_owned(),
        "ar" | "ara" => "ar".to_owned(),
        "he" | "heb" | "iw" => "he".to_owned(),
        "hi" | "hin" => "hi".to_owned(),
        "el" | "ell" | "gre" => "el".to_owned(),
        "cs" | "ces" | "cze" => "cs".to_owned(),
        "uk" | "ukr" => "uk".to_owned(),
        "vi" | "vie" => "vi".to_owned(),
        "th" | "tha" => "th".to_owned(),
        "id" | "ind" => "id".to_owned(),
        "ro" | "ron" | "rum" => "ro".to_owned(),
        "hu" | "hun" => "hu".to_owned(),
        "ca" | "cat" => "ca".to_owned(),
        "la" | "lat" => "la".to_owned(),
        _ => {
            if let Some((code, _, _)) = BUILTIN_LANGUAGES.iter().find(|(c, _, name)| {
                c.eq_ignore_ascii_case(&normalized) || name.eq_ignore_ascii_case(&normalized)
            }) {
                (*code).to_owned()
            } else {
                normalized
            }
        }
    }
}

/// Format a book language code cleanly with its flag and human name for read-only display.
pub fn format_language_display(raw: &str) -> String {
    let canonical = canonical_language_code(raw);
    if canonical.is_empty() {
        return String::new();
    }
    if let Some((code, flag, name)) = BUILTIN_LANGUAGES
        .iter()
        .find(|(c, _, _)| c.eq_ignore_ascii_case(&canonical))
    {
        format!("{flag} {name} ({code})")
    } else {
        format!("🌐 {canonical}")
    }
}

/// Dropdown item for choosing a book's language with flag emoji, display name, and ISO code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BookLanguageItem {
    pub code: String,
    pub flag: String,
    pub name: String,
}

impl BookLanguageItem {
    pub fn catalog_for(current_raw: &str) -> Vec<Self> {
        let canonical = canonical_language_code(current_raw);
        let mut items: Vec<Self> = BUILTIN_LANGUAGES
            .iter()
            .map(|(code, flag, name)| Self {
                code: (*code).to_owned(),
                flag: (*flag).to_owned(),
                name: (*name).to_owned(),
            })
            .collect();
        if !canonical.is_empty()
            && !items
                .iter()
                .any(|item| item.code.eq_ignore_ascii_case(&canonical))
        {
            items.insert(
                0,
                Self {
                    code: canonical.clone(),
                    flag: "🌐".to_owned(),
                    name: canonical,
                },
            );
        }
        items
    }
}

impl SelectItem for BookLanguageItem {
    type Value = String;

    fn title(&self) -> SharedString {
        SharedString::from(format!("{} {}", self.flag, self.name))
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_shrink_0().child(self.flag.clone()))
                    .child(div().flex_1().min_w_0().truncate().child(self.name.clone())),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted)
                    .child(self.code.clone()),
            )
    }

    fn value(&self) -> &Self::Value {
        &self.code
    }

    fn matches(&self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        self.name.to_lowercase().contains(&q)
            || self.code.to_lowercase().contains(&q)
            || self.flag.contains(&q)
    }
}
