use super::super::actions::*;
use super::super::*;
use gpui_kit::{
    assets::IconName as I,
    component::{native_menu::NativeMenu, *},
};

impl KindleThing {
    pub(super) fn show_preset_context_menu(
        &self,
        preset_id: String,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        NativeMenu::new()
            .menu_with_icon(
                "Edit…",
                Icon::new(I::Pencil),
                Box::new(EditPresetAction {
                    id: preset_id.clone(),
                }),
            )
            .menu_with_icon(
                "Duplicate",
                Icon::new(I::Copy),
                Box::new(DuplicatePresetAction {
                    id: preset_id.clone(),
                }),
            )
            .separator()
            .menu_with_icon(
                "Delete",
                Icon::new(I::Trash),
                Box::new(DeletePresetAction { id: preset_id }),
            )
            .show(position, window, cx);
    }

    pub(super) fn show_book_context_menu(
        &self,
        book_id: &str,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(book) = self.books.iter().find(|b| b.id == book_id) else {
            return;
        };
        self.focus.focus(window, cx);
        let id = book.id.clone();
        let is_active = self.active.as_deref() == Some(book.id.as_str());
        let editable = book.editable() && !is_active;
        let comic = book.kind == "comic";

        let mut menu = NativeMenu::new().menu_with_icon(
            if editable {
                "Edit details…"
            } else {
                "View details…"
            },
            Icon::new(if editable { I::Pencil } else { I::Info }),
            Box::new(OpenBookDetailsAction { id: id.clone() }),
        );

        menu = menu.menu_with_icon_disabled(
            "Preview pages…",
            Icon::new(I::Eye),
            !self.engine_ready(),
            Box::new(PreviewBookAction { id: id.clone() }),
        );

        if !comic && editable {
            let mut preset_menu = NativeMenu::new().menu_with_check(
                "None (Publisher defaults)",
                book.typography_preset_id.is_none(),
                Box::new(AssignBookPresetAction {
                    book_id: id.clone(),
                    preset_id: None,
                }),
            );
            if !self.settings.typography_presets.is_empty() {
                preset_menu = preset_menu.separator();
                for preset in &self.settings.typography_presets {
                    let checked = book.typography_preset_id.as_deref() == Some(preset.id.as_str());
                    preset_menu = preset_menu.menu_with_check(
                        preset.name.clone(),
                        checked,
                        Box::new(AssignBookPresetAction {
                            book_id: id.clone(),
                            preset_id: Some(preset.id.clone()),
                        }),
                    );
                }
            }
            preset_menu = preset_menu.separator().menu_with_icon(
                "New preset…",
                Icon::new(I::Plus),
                Box::new(OpenNewPresetAction {
                    assign_to_book_id: Some(id.clone()),
                }),
            );
            menu = menu.submenu("Reading preset", preset_menu);
        }

        if editable && book_is_pdf(book) {
            let is_auto = book.overrides.pdf_mode.is_none() && book.overrides.pdf_reflow.is_none();
            let is_replica = book.overrides.pdf_mode == Some(PdfMode::PrintReplica)
                || (book.overrides.pdf_mode.is_none() && book.overrides.pdf_reflow == Some(false));
            let is_reflow = book.overrides.pdf_mode == Some(PdfMode::Reflow)
                || (book.overrides.pdf_mode.is_none() && book.overrides.pdf_reflow == Some(true));
            let is_comic_pdf = book.overrides.pdf_mode == Some(PdfMode::Comic);
            let pdf_menu = NativeMenu::new()
                .menu_with_check(
                    "Auto (Global default)",
                    is_auto,
                    Box::new(SetBookPdfModeAction {
                        book_id: id.clone(),
                        mode: None,
                    }),
                )
                .separator()
                .menu_with_check(
                    "Print Replica (fixed pages)",
                    is_replica,
                    Box::new(SetBookPdfModeAction {
                        book_id: id.clone(),
                        mode: Some(PdfMode::PrintReplica),
                    }),
                )
                .menu_with_check(
                    "Reflowable (extract text)",
                    is_reflow,
                    Box::new(SetBookPdfModeAction {
                        book_id: id.clone(),
                        mode: Some(PdfMode::Reflow),
                    }),
                )
                .menu_with_check(
                    "Comic (image panels)",
                    is_comic_pdf,
                    Box::new(SetBookPdfModeAction {
                        book_id: id.clone(),
                        mode: Some(PdfMode::Comic),
                    }),
                );
            menu = menu.submenu("PDF mode", pdf_menu);
        }

        if editable {
            let engine_disabled = !self.engine_ready();
            menu = menu
                .separator()
                .menu_with_icon_disabled(
                    "Match metadata…",
                    Icon::new(I::Sparkles),
                    engine_disabled,
                    Box::new(MatchMetadataAction {
                        id: id.clone(),
                        start_on_covers: false,
                    }),
                )
                .menu_with_icon_disabled(
                    "Cover gallery…",
                    Icon::new(I::Image),
                    engine_disabled,
                    Box::new(MatchMetadataAction {
                        id: id.clone(),
                        start_on_covers: true,
                    }),
                )
                .menu_with_icon_disabled(
                    "Save metadata sidecar",
                    Icon::new(I::Save),
                    engine_disabled,
                    Box::new(WriteSidecarAction { id: id.clone() }),
                );
        }

        if is_active {
            menu = menu.separator().menu_with_icon_disabled(
                "Cancel conversion",
                Icon::new(I::X),
                self.cancelling_id.as_deref() == Some(book.id.as_str()),
                Box::new(CancelBookAction { id: id.clone() }),
            );
        }

        menu = menu.separator();

        if book.status == Status::Failed {
            menu = menu.menu_with_icon_disabled(
                "Retry",
                Icon::new(I::RotateCw),
                self.active.is_some() || !self.engine_ready(),
                Box::new(RetryBookAction { id: id.clone() }),
            );
        }
        if book.status == Status::Complete {
            menu = menu.menu_with_icon_disabled(
                "Queue again",
                Icon::new(I::RotateCcw),
                is_active,
                Box::new(RequeueBookAction { id: id.clone() }),
            );
        }
        if book.output.is_some() {
            menu = menu
                .menu_with_icon(
                    "Export KFX…",
                    Icon::new(I::Download),
                    Box::new(ExportBookAction { id: id.clone() }),
                )
                .menu_with_icon(
                    "Show converted book",
                    Icon::new(I::FolderOpen),
                    Box::new(RevealBookOutputAction { id: id.clone() }),
                );
        }
        menu = menu.menu_with_icon(
            "Show source",
            Icon::new(I::Folder),
            Box::new(RevealBookSourceAction { id: id.clone() }),
        );
        if book.status == Status::Failed {
            menu = menu.menu_with_icon(
                "View conversion logs",
                Icon::new(I::FileText),
                Box::new(RevealLogsAction),
            );
        }

        if !book.status.active() && !is_active {
            menu = menu.separator().menu_with_icon(
                if book.status == Status::Complete {
                    "Remove from list"
                } else {
                    "Remove from queue"
                },
                Icon::new(I::Trash),
                Box::new(RemoveBookAction { id }),
            );
        }

        menu.show(position, window, cx);
    }

    pub(super) fn show_bulk_preset_menu(
        &self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        let selected_ids = self.selected_active_book_ids();
        let selected_set: HashSet<&str> = selected_ids.iter().map(String::as_str).collect();
        let editable_book_presets: Vec<Option<&str>> = self
            .books
            .iter()
            .filter(|b| {
                selected_set.contains(b.id.as_str())
                    && self.active.as_deref() != Some(b.id.as_str())
                    && b.editable()
                    && b.kind != "comic"
            })
            .map(|b| b.typography_preset_id.as_deref())
            .collect();
        let shared_preset: Option<Option<&str>> = if let Some(&first) =
            editable_book_presets.first()
            && editable_book_presets.iter().all(|&p| p == first)
        {
            Some(first)
        } else {
            None
        };

        let mut menu = NativeMenu::new().menu_with_check(
            "None (Publisher defaults)",
            shared_preset == Some(None),
            Box::new(BulkAssignPresetAction { preset_id: None }),
        );
        if !self.settings.typography_presets.is_empty() {
            menu = menu.separator();
            for preset in &self.settings.typography_presets {
                let checked = shared_preset == Some(Some(preset.id.as_str()));
                menu = menu.menu_with_check(
                    preset.name.clone(),
                    checked,
                    Box::new(BulkAssignPresetAction {
                        preset_id: Some(preset.id.clone()),
                    }),
                );
            }
        }
        menu.show(position, window, cx);
    }

    pub(super) fn show_sources_menu(
        &self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus.focus(window, cx);
        let active_dl = self.online_search.active_download_count();
        let dl_label = if active_dl > 0 {
            format!("Online download queue ({active_dl} active)")
        } else {
            "Online download queue".to_owned()
        };
        NativeMenu::new()
            .menu_with_icon(
                "Search books & comics…",
                Icon::new(I::Search),
                Box::new(OpenOnlineSearchAction { tab: 0 }),
            )
            .menu_with_icon(
                "Z-Library books…",
                Icon::new(I::BookOpen),
                Box::new(OpenOnlineSearchAction { tab: 1 }),
            )
            .menu_with_icon(
                dl_label,
                Icon::new(I::Download),
                Box::new(OpenOnlineSearchAction { tab: 3 }),
            )
            .separator()
            .menu_with_icon(
                "Calibre library…",
                Icon::new(I::FolderOpen),
                Box::new(OpenCalibreSourceAction),
            )
            .menu_with_icon(
                if self.url_bar_open {
                    "Hide web article URL bar"
                } else {
                    "Web article URL…"
                },
                Icon::new(I::Globe),
                Box::new(ToggleWebUrlSourceAction),
            )
            .menu_with_icon(
                "Paste from clipboard",
                Icon::new(I::Copy),
                Box::new(PasteClipboardSourceAction),
            )
            .separator()
            .menu_with_icon(
                "Z-Library settings…",
                Icon::new(I::Settings),
                Box::new(OpenZlibSettingsAction),
            )
            .show(position, window, cx);
    }
}
