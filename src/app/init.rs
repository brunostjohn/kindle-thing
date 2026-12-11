use super::init_inputs::build_init_ui_controls;
use super::*;

impl KindleThing {
    pub fn new(
        root: PathBuf,
        imports: Vec<PathBuf>,
        incoming: async_channel::Receiver<Vec<PathBuf>>,
        #[cfg(not(feature = "fake-ui"))] instance_lock: std::fs::File,
        #[cfg(not(feature = "fake-ui"))] ipc_guard: Option<InstanceIpcGuard>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(feature = "fake-ui")]
        let (books, notice) = (crate::engine::fake::seed_sample_books(&root), None);
        #[cfg(not(feature = "fake-ui"))]
        let (books, notice) = match restore_books(&root.join("queue.json")) {
            Ok(books) => (books, None),
            Err(error) => {
                let backup = root.join(format!("queue-unreadable-{}.json", uuid::Uuid::new_v4()));
                let notice = match std::fs::copy(root.join("queue.json"), &backup) {
                    Ok(_) => format!(
                        "Couldn't read the saved queue: {error}. A backup was saved as {}.",
                        backup.display()
                    ),
                    Err(copy_err) => format!(
                        "Couldn't read the saved queue ({error}) or back it up ({copy_err}). Starting with an empty queue."
                    ),
                };
                (Vec::new(), Some(notice))
            }
        };
        let (settings, settings_notice) = match Settings::load(&root) {
            Ok(value) => (value, None),
            Err(error) => (
                Settings::default(),
                Some(format!("Couldn't read saved settings: {error}")),
            ),
        };
        appearance::setup_menus(cx);
        appearance::apply_system(window, cx);
        let controls = build_init_ui_controls(&root, &settings, window, cx);

        let weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            weak.update(cx, |this, cx| this.can_close(cx))
                .unwrap_or(true)
        });
        let main_window = window.window_handle();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        #[cfg(feature = "fake-ui")]
        let fake_sandbox = FakeSandboxGuard(root.clone());
        let mut app = Self {
            main_window,
            books,
            settings,
            completed_view: false,
            device_view: false,
            calibre_view: false,
            settings_view: false,
            reader_notes_view: false,
            online_search_view: false,
            root: root.clone(),
            #[cfg(feature = "fake-ui")]
            fake_sample_seq: 0,
            #[cfg(feature = "fake-ui")]
            show_fps: true,
            engine: None,
            engine_state: EngineState::Starting,
            device_detected: false,
            connected: false,
            device_ejected: false,
            device_action: None,
            device_name: "Your Kindle".into(),
            device_serial: None,
            active_profile_name: None,
            detected_kindle_model: None,
            device_supports_system_thumbnails: None,
            device_free_bytes: None,
            device_total_bytes: None,
            device_books: Vec::new(),
            device_stats: DeviceBooksStats::default(),
            device_index: RemoteDeviceIndex::default(),
            local_library_index: LocalLibraryIndex::default(),
            book_on_kindle: Vec::new(),
            book_is_duplicate: Vec::new(),
            calibre_on_kindle: Vec::new(),
            calibre_on_kindle_dirty: true,
            device_progress_filter: DeviceProgressFilter::All,
            device_loading: false,
            device_search_input: controls.device_search_input,
            remote_cover_images: HashMap::new(),
            remote_cover_gen: 0,
            calibre_root: None,
            calibre_books: Vec::new(),
            calibre_total_candidates: 0,
            calibre_loading: false,
            calibre_scan_gen: 0,
            pending_calibre_scan: None,
            calibre_search_input: controls.calibre_search_input,
            calibre_unqueued_count: 0,
            queue_search_input: controls.queue_search_input,
            completed_search_input: controls.completed_search_input,
            preset_search_input: controls.preset_search_input,
            kindle_model_select: controls.kindle_model_select,
            queue_scroll: StickyScrollHandle::new(),
            completed_scroll: StickyScrollHandle::new(),
            device_scroll: StickyScrollHandle::new(),
            calibre_scroll: StickyScrollHandle::new(),
            presets_scroll: StickyScrollHandle::new(),
            queue_cache: VirtualListCache::new(),
            completed_cache: VirtualListCache::new(),
            device_cache: VirtualListCache::new(),
            calibre_cache: VirtualListCache::new(),
            presets_cache: VirtualListCache::new(),
            queued_sources: HashSet::new(),
            queued_count: 0,
            completed_count: 0,
            eligible_for_batch: false,
            needs_conversion: false,
            mergeable_comics: 0,
            mergeable_docs: 0,
            selected_queue_ids: HashSet::new(),
            selected_completed_ids: HashSet::new(),
            selected_calibre_dirs: HashSet::new(),
            selected_device_paths: HashSet::new(),
            selection_anchor: None,
            focused_row_index: None,
            command_palette: controls.command_palette,
            metadata_modal: None,
            metadata_modal_subs: Vec::new(),
            meta_search_gen: 0,
            cover_search_gen: 0,
            bulk_modal: None,
            bulk_modal_subs: Vec::new(),
            device_meta_modal: None,
            device_meta_modal_subs: Vec::new(),
            auto_group_modal: None,
            pdoc_upgrade_modal: None,
            pdoc_upgrade_modal_subs: Vec::new(),
            pdoc_upgrade_scanning: false,
            pdoc_upgrade_req_gen: 0,
            reader_notes: controls.reader_notes,
            online_search: controls.online_search,
            zlib_session: controls.zlib_session,
            zlib_auth_busy: false,
            zlib_auth_error: None,
            zlib_show_cookie_login: false,
            zlib_probing_domains: false,
            zlib_domain_probes: Vec::new(),
            zlib_domain_input: controls.zlib_domain_input,
            zlib_email_input: controls.zlib_email_input,
            zlib_password_input: controls.zlib_password_input,
            zlib_userid_input: controls.zlib_userid_input,
            zlib_userkey_input: controls.zlib_userkey_input,
            pending_download_prefills: HashMap::new(),
            pending_lookup_counts: HashMap::new(),
            persist_worker: PersistWorker::new(root),
            persist_dirty: false,
            persist_gen: 0,
            sdr_backups: Vec::new(),
            sdr_busy: false,
            book_toc_cache: HashMap::new(),
            book_toc_loading: HashSet::new(),
            pending_live_preview_book_id: None,
            cover_cache: CoverThumbCache::new(),
            pending_inspects: VecDeque::new(),
            in_flight_inspects: HashSet::new(),
            title_bar_view: controls.title_bar_view,
            settings_header_view: controls.settings_header_view,
            selection_bar_anim: SelectionBarAnimState::default(),
            notice: notice.or(settings_notice),
            active: None,
            active_progress: 0.0,
            last_progress_notify: None,
            cancelling_id: None,
            splitting_id: None,
            pending: VecDeque::new(),
            batch_total: 0,
            batch_completed: 0,
            running: false,
            copy_mode: true,
            url_input: controls.url_input,
            url_bar_open: false,
            url_importing: false,
            book_window: None,
            book_window_id: None,
            book_window_opening: false,
            preset_window: None,
            preset_window_opening: false,
            preview_window: None,
            preview_window_opening: false,
            book_preview_window: None,
            book_preview_window_opening: false,
            focus,
            update_state: UpdateState::Idle,
            update_cancel: None,
            update_restart_path: None,
            update_generation: 0,
            agent_skill_status: kt_core::agent_skill::AgentSkillStatus::default(),
            cli_install_status: kt_core::agent_skill::CliInstallStatus::default(),
            agent_cli_feedback: None,
            #[cfg(not(feature = "fake-ui"))]
            _instance_lock: Some(instance_lock),
            #[cfg(not(feature = "fake-ui"))]
            _ipc_guard: ipc_guard,
            #[cfg(feature = "fake-ui")]
            _fake_sandbox: fake_sandbox,
            _subscriptions: controls.subscriptions,
        };
        #[cfg(feature = "fake-ui")]
        let engine_start = Engine::start_fake(&app.root);
        #[cfg(not(feature = "fake-ui"))]
        let engine_start = Engine::start(&app.root);
        match engine_start {
            Ok((engine, receiver)) => {
                app.engine = Some(engine);
                cx.spawn_in(window, async move |this, cx| {
                    while let Ok(first) = receiver.recv().await {
                        let mut batch = Vec::with_capacity(16);
                        batch.push(first);
                        while batch.len() < 64
                            && let Ok(next) = receiver.try_recv()
                        {
                            batch.push(next);
                        }
                        let coalesced = coalesce_engine_events(batch);
                        if this
                            .update_in(cx, |view, window, cx| {
                                view.handle_events_batch(coalesced, window, cx)
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => {
                app.engine_state = EngineState::Stopped;
                app.notice = Some(error.to_string());
            }
        }
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(paths) = incoming.recv().await {
                if this
                    .update_in(cx, |view, window, cx| {
                        window.activate_window();
                        cx.activate(true);
                        if !paths.is_empty() {
                            view.import_paths(paths, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        app.sync_agent_skills_on_launch();
        app.invalidate_book_caches();
        if !imports.is_empty() {
            app.import_paths(imports, window, cx);
        }
        #[cfg(not(feature = "fake-ui"))]
        app.start_update(true, window, cx);
        app
    }
}
