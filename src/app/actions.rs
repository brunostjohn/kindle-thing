use gpui_kit::Action;
use serde::Deserialize;

// ============================================================================
// Native OS Context Menu & Dropdown Actions
// ============================================================================

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct OpenBookDetailsAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct PreviewBookAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct AssignBookPresetAction {
    pub book_id: String,
    pub preset_id: Option<String>,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct OpenNewPresetAction {
    /// When set, saving the newly created preset immediately assigns it to this book.
    pub assign_to_book_id: Option<String>,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct EditPresetAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct DuplicatePresetAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct DeletePresetAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct ExportBookAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct RevealBookOutputAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct RevealBookSourceAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct RetryBookAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct RequeueBookAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct RemoveBookAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct RevealLogsAction;

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct DeleteDeviceBookAction {
    pub filename: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct EditDeviceBookMetadataAction {
    pub target: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct ReprocessDeviceBookAction {
    pub target: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct SwapDeviceBookCoverAction {
    pub target: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct UpgradePdocToEbokAction {
    pub target: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct AddCalibreBookAction {
    pub book_dir: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct RevealCalibreBookAction {
    pub book_dir: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct MatchMetadataAction {
    pub id: String,
    pub start_on_covers: bool,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct WriteSidecarAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct CancelBookAction {
    pub id: String,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct BulkAssignPresetAction {
    pub preset_id: Option<String>,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct SetBookPdfModeAction {
    pub book_id: String,
    pub mode: Option<crate::settings::PdfMode>,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct OpenOnlineSearchAction {
    pub tab: u8,
}

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct OpenCalibreSourceAction;

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct ToggleWebUrlSourceAction;

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct PasteClipboardSourceAction;

#[derive(Action, Clone, PartialEq, Deserialize)]
#[action(namespace = kindle_thing, no_json)]
pub struct OpenZlibSettingsAction;
