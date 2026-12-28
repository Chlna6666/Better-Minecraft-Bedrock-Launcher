use super::state::{ElementVisualTransform, InputModality, PresentationState};
use super::*;

/// Default logical window size before applying display bounds.
pub const DEFAULT_WINDOW_SIZE: Size<Pixels> = size(px(1536.), px(864.));

fn default_bounds(display_id: Option<DisplayId>, cx: &mut App) -> Bounds<Pixels> {
    const DEFAULT_WINDOW_OFFSET: Point<Pixels> = point(px(0.), px(35.));

    cx.active_window()
        .and_then(|handle| {
            cx.windows
                .get(handle.window_id())?
                .as_deref()
                .map(Window::bounds)
        })
        .map(|mut bounds| {
            bounds.origin += DEFAULT_WINDOW_OFFSET;
            bounds
        })
        .unwrap_or_else(|| {
            let display = display_id
                .map(|id| cx.find_display(id))
                .unwrap_or_else(|| cx.primary_display());

            display
                .map(|display| display.default_bounds())
                .unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), DEFAULT_WINDOW_SIZE))
        })
}

impl Window {
    fn update_visibility(&mut self, visibility: WindowVisibility, cx: &mut App) {
        if self.visibility == visibility {
            return;
        }

        self.visibility = visibility;
        self.reset_dirty_to_present_timing(visibility.is_visible());
        record_visibility(self.handle.window_id().as_u64(), visibility.is_visible());
        #[cfg(feature = "profiler")]
        crate::diagnostics::foreground_profiler::record_window_visibility(
            self.handle.window_id().as_u64(),
            visibility.is_visible(),
        );
        self.visibility_observers
            .clone()
            .retain(|callback| callback(visibility, self, cx));
        self.presentation_visibility_changed();
    }

    /// Re-reads native window visibility after a platform lifecycle transition.
    ///
    /// Some platforms may not deliver ordinary visibility notifications while the system is
    /// suspended. Wake handling uses this to re-establish the authoritative visibility epoch.
    pub(crate) fn refresh_visibility(&mut self, cx: &mut App) {
        self.update_visibility(self.platform_window.visibility(), cx);
    }

    pub(crate) fn new(
        handle: AnyWindowHandle,
        options: WindowOptions,
        cx: &mut App,
    ) -> Result<Self> {
        let metrics_registration = crate::diagnostics::performance_metrics::window::WindowMetricsRegistration::new(
            handle.window_id().as_u64(),
        );
        let WindowOptions {
            window_bounds,
            titlebar,
            window_icon,
            focus,
            show,
            kind,
            is_movable,
            is_resizable,
            is_minimizable,
            display_id,
            window_background,
            #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
            initial_background,
            window_corner_preference,
            app_id,
            window_min_size,
            window_decorations,
            frame_clock,
            inactive_frame_clock,
            #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
            tabbing_identifier,
        } = options;
        let transparent_caption_height = titlebar.as_ref().and_then(|titlebar| {
            titlebar
                .appears_transparent
                .then_some(titlebar.transparent_caption_height.unwrap_or(px(32.0)))
        });
        let bounds = window_bounds
            .map(|bounds| bounds.bounds())
            .unwrap_or_else(|| default_bounds(display_id, cx));
        let mut platform_window = cx.platform.open_window(
            handle,
            WindowParams {
                bounds,
                titlebar,
                window_icons: window_icon
                    .map(|icon| std::sync::Arc::from([icon]))
                    .unwrap_or_else(|| cx.default_window_icons.clone()),
                kind,
                is_movable,
                is_resizable,
                is_minimizable,
                focus,
                show,
                display_id,
                window_background,
                #[cfg(target_os = "windows")]
                initial_background,
                window_min_size,
                window_corner_preference,
                #[cfg(target_os = "macos")]
                tabbing_identifier,
            },
        )?;
        platform_window.set_frame_interval(frame_clock.interval());
        platform_window
            .set_inactive_frame_interval(inactive_frame_clock.and_then(|clock| clock.interval()));

        let tab_bar_visible = platform_window.tab_bar_visible();
        WindowTabRegistry::init_visible(cx, tab_bar_visible);
        if let Some(tabs) = platform_window.tabbed_windows() {
            WindowTabRegistry::add_tab(cx, handle.window_id(), tabs);
        }

        let display_id = platform_window.display_id();
        let sprite_atlas = platform_window.sprite_atlas();
        let image_pipeline_config = cx.image_pipeline_config();
        let mouse_position = platform_window.mouse_position();
        let modifiers = platform_window.modifiers();
        let capslock = platform_window.capslock();
        let content_size = platform_window.content_size();
        let scale_factor = platform_window.scale_factor();
        let appearance = platform_window.appearance();
        let text_system = Rc::new(WindowTextSystem::new(cx.text_system().clone()));
        let invalidator = WindowInvalidator::new();
        let dirty_frame_diagnostics = Rc::new(RefCell::new(DirtyFrameDiagnostics::default()));
        invalidator.set_dirty_frame_diagnostics(dirty_frame_diagnostics.clone());
        let active = Rc::new(Cell::new(platform_window.is_active()));
        let hovered = Rc::new(Cell::new(platform_window.is_hovered()));
        let needs_present = Rc::new(Cell::new(false));
        let now = Instant::now();
        let last_input_timestamp = Rc::new(Cell::new(now - Duration::from_secs(2)));
        let async_app = cx.to_async();
        let frame_watchdog = Rc::new(Cell::new(FrameWatchdog::default()));
        let inactive_animation_frame_pending = Rc::new(Cell::new(false));
        let animation_frame_pending_entities = Rc::new(RefCell::new(FxHashSet::default()));
        let animation_engine = Rc::new(RefCell::new(AnimationEngine::new()));
        let deadline_invalidation_pending = Rc::new(RefCell::new(FxHashMap::default()));
        let deadline_invalidation_generation = Rc::new(Cell::new(0));

        platform_window
            .request_decorations(window_decorations.unwrap_or(WindowDecorations::Server));
        platform_window.set_background_appearance(window_background);

        if let Some(ref window_open_state) = window_bounds {
            match window_open_state {
                WindowBounds::Fullscreen(_) => platform_window.toggle_fullscreen(),
                WindowBounds::Maximized(_) => platform_window.zoom(),
                WindowBounds::Windowed(_) => {}
            }
        }

        platform_window.on_close(Box::new({
            let window_id = handle.window_id();
            let cx = cx.to_async();
            move || {
                // Native destruction can re-enter while the app is borrowed.
                // Queue cleanup without borrowing the app from this callback.
                cx.spawn(async move |cx| {
                    let _ = cx.update(|cx| {
                        #[cfg(feature = "profiler")]
                        crate::diagnostics::foreground_profiler::record_window_closed(
                            window_id.as_u64(),
                        );
                        if cx.windows.contains_key(window_id) {
                            handle
                                .update(cx, |_, window, _| window.remove_window())
                                .log_err();
                        }
                        WindowTabRegistry::remove_tab(cx, window_id);
                    });
                })
                .detach();
            }
        }));
        let (frame_request_sender, frame_request_receiver) =
            crate::PlatformFrameRequestSender::channel();
        cx.spawn_stream(
            frame_request_receiver.into_stream(),
            move |frame_request, cx| {
                let result = handle.update(cx, |_, window, cx| {
                    window.run_platform_frame(frame_request, cx);
                });
                let Some(()) = ignore_window_not_found(result) else {
                    return;
                };
            },
        )
        .detach();
        platform_window.set_frame_request_sender(frame_request_sender);
        platform_window.on_live_resize_frame(Box::new({
            let mut cx = cx.to_async();
            move |request| match handle.update(&mut cx, |_, window, cx| {
                window.run_platform_frame(request, cx);
            }) {
                Ok(()) => true,
                Err(error) => {
                    log::trace!("deferring native resize frame to its UI owner: {error:#}");
                    false
                }
            }
        }));
        let (animation_completion_sender, animation_completion_receiver) =
            futures::channel::mpsc::unbounded();
        cx.spawn_stream(animation_completion_receiver, move |completion, cx| {
            let result = handle.update(cx, |_, window, _| {
                window.presentation_animation_completed(completion);
            });
            let Some(()) = ignore_window_not_found(result) else {
                return;
            };
        })
        .detach();
        platform_window.set_animation_completion_sender(animation_completion_sender);
        platform_window.on_resize(Box::new({
            let mut cx = cx.to_async();
            let foreground_executor = cx.foreground_executor().clone();
            // Native WM_SIZE can be delivered from a nested drag/resize message loop while
            // a GPUI App/Window update is borrowed. Keep the synchronous low-latency path
            // when possible, and coalesce any reentrant retries into one foreground task.
            // Each attempt re-reads the platform's latest authoritative viewport size.
            let retry_scheduled = Rc::new(Cell::new(false));
            move |_, _| {
                if retry_scheduled.get() {
                    return;
                }
                match handle.update(&mut cx, |_, window, cx| window.content_bounds_changed(cx)) {
                    Ok(()) => {}
                    Err(error) if error.to_string() == "window not found" => {}
                    Err(error) => {
                        log::debug!("deferring reentrant GPUI resize callback: {error:#}");
                        retry_scheduled.set(true);
                        let mut cx = cx.clone();
                        let retry_scheduled = retry_scheduled.clone();
                        foreground_executor
                            .spawn(async move {
                                // The newest native size must not be lost when a
                                // foreground App/Window borrow outlives the original WM_SIZE.
                                // One task per window retries with capped backoff until the
                                // borrower releases; idle windows do not poll or redraw.
                                let mut delay_ms = 1_u64;
                                loop {
                                    match handle.update(&mut cx, |_, window, cx| {
                                        window.content_bounds_changed(cx)
                                    }) {
                                        Ok(()) => break,
                                        Err(error) if error.to_string() == "window not found" => {
                                            break;
                                        }
                                        Err(error)
                                            if error.to_string().contains("already borrowed") =>
                                        {
                                            log::trace!(
                                                "GPUI resize callback remains borrowed: {error:#}"
                                            );
                                            cx.background_executor()
                                                .timer(Duration::from_millis(delay_ms))
                                                .await;
                                            delay_ms = (delay_ms * 2).min(32);
                                        }
                                        Err(error) => {
                                            log::warn!(
                                                "GPUI resize callback failed permanently: {error:#}"
                                            );
                                            break;
                                        }
                                    }
                                }
                                retry_scheduled.set(false);
                            })
                            .detach();
                    }
                }
            }
        }));
        platform_window.on_moved(Box::new({
            let mut cx = cx.to_async();
            move || {
                let _ = ignore_window_not_found(
                    handle.update(&mut cx, |_, window, cx| window.window_origin_changed(cx)),
                );
            }
        }));
        platform_window.on_appearance_changed(Box::new({
            let cx = cx.to_async();
            let foreground_executor = cx.foreground_executor().clone();
            move || {
                let mut cx = cx.clone();
                // Native appearance changes may synchronously call back while App is already
                // borrowed. Always defer the Window update to the foreground executor.
                foreground_executor
                    .spawn(async move {
                        let _ = ignore_window_not_found(
                            handle.update(&mut cx, |_, window, cx| window.appearance_changed(cx)),
                        );
                    })
                    .detach();
            }
        }));
        platform_window.on_visibility_change(Box::new({
            let mut cx = cx.to_async();
            move |visibility| {
                let _ = ignore_window_not_found(handle.update(&mut cx, |_, window, cx| {
                    window.update_visibility(visibility, cx);
                }));
            }
        }));
        #[cfg(target_os = "android")]
        platform_window.on_render_resources_lost(Box::new({
            let cx = cx.to_async();
            let executor = cx.foreground_executor().clone();
            move || {
                let mut cx = cx.clone();
                executor.spawn(async move {
                    let _ = ignore_window_not_found(handle.update(&mut cx, |_, window, _| {
                        window.animated_image_slots.clear();
                        window.image_paint_tile_cache.clear();
                        window.element_states.release_image_bitmaps();
                        window.force_full_redraw.set(true);
                        window.refresh();
                    }));
                }).detach();
            }
        }));
        platform_window.on_active_status_change(Box::new({
            let cx = cx.to_async();
            let foreground_executor = cx.foreground_executor().clone();
            move |active| {
                let mut cx = cx.clone();
                // Native active-state registration can synchronously report the current snapshot
                // while App::open_window still holds App's mutable borrow. Defer the Window update
                // until that borrow is released.
                foreground_executor
                    .spawn(async move {
                        let _ = ignore_window_not_found(handle.update(&mut cx, |_, window, cx| {
                            window.active.set(active);
                            if !active {
                                window.dismiss_passive_tooltip(false);
                            }
                            if !active && window.trim_memory_on_hidden {
                                // Trimming immediately would force a full redecode and atlas
                                // re-upload on a quick refocus, so defer it until the window has
                                // stayed inactive for a while.
                                window.schedule_deactivation_memory_trim();
                            }
                            if active {
                                window.deactivation_trim_task = None;
                                window.last_inactive_animation_frame.set(None);
                                window.inactive_animation_frame_pending.set(false);
                                window.frame_throttle.clear_delay();
                            }
                            window.modifiers = window.platform_window.modifiers();
                            window.capslock = window.platform_window.capslock();
                            window
                                .activation_observers
                                .clone()
                                .retain(|callback| callback(window, cx));

                            let previous_scale_factor = window.scale_factor;
                            let previous_viewport_size = window.viewport_size;
                            let previous_display_id = window.display_id;
                            window.content_bounds_changed(cx);
                            let platform_geometry_changed = previous_scale_factor
                                != window.scale_factor
                                || previous_viewport_size != window.viewport_size
                                || previous_display_id != window.display_id;
                            if !platform_geometry_changed {
                                // Window activation changes focus-event semantics but does not
                                // invalidate application layout or scene content by itself. Produce
                                // a replay-only frame so `window_active` and focus observers advance
                                // without forcing every AnyView/retained element through MissRefresh.
                                window.redraw_without_view_cache_refresh();
                            }
                            if active {
                                window.rearm_platform_frame_watchdog();
                            }

                            WindowTabRegistry::update_last_active(cx, window.handle.id);
                        }));
                    })
                    .detach();
            }
        }));
        platform_window.on_hover_status_change(Box::new({
            let mut cx = cx.to_async();
            move |active| {
                let _ = ignore_window_not_found(handle.update(&mut cx, |_, window, cx| {
                    // CursorEntered does not carry a fresh pointer coordinate. Re-evaluating the
                    // client resize edge here would reuse the last CursorLeft position and can
                    // leave a stale horizontal/vertical resize cursor in the middle of the window.
                    // Normalize the boundary transition to Arrow; the first real MouseMove then
                    // restores the current element/resize cursor from its fresh coordinate.
                    window.hovered.set(active);
                    cx.platform.set_cursor_style(CursorStyle::Arrow);
                }));
            }
        }));
        platform_window.on_input({
            let mut cx = cx.to_async();
            Box::new(move |event| {
                ignore_window_not_found(
                    handle.update(&mut cx, |_, window, cx| window.dispatch_event(event, cx)),
                )
                .unwrap_or(DispatchEventResult::default())
            })
        });
        platform_window.on_hit_test_window_control({
            let mut cx = cx.to_async();
            Box::new(move || {
                ignore_window_not_found(handle.update(&mut cx, |_, window, _cx| {
                    for (area, hitbox) in window.rendered_frame.window_control_hitboxes.iter().rev()
                    {
                        if window.mouse_hit_test.ids.contains(&hitbox.id) {
                            return Some(*area);
                        }
                    }
                    None
                }))
                .unwrap_or(None)
            })
        });
        platform_window.on_move_tab_to_new_window({
            let mut cx = cx.to_async();
            Box::new(move || {
                let _ = ignore_window_not_found(handle.update(&mut cx, |_, _window, cx| {
                    WindowTabRegistry::move_tab_to_new_window(cx, handle.window_id());
                }));
            })
        });
        platform_window.on_merge_all_windows({
            let mut cx = cx.to_async();
            Box::new(move || {
                let _ = ignore_window_not_found(handle.update(&mut cx, |_, _window, cx| {
                    WindowTabRegistry::merge_all_windows(cx, handle.window_id());
                }));
            })
        });
        platform_window.on_select_next_tab({
            let mut cx = cx.to_async();
            Box::new(move || {
                let _ = ignore_window_not_found(handle.update(&mut cx, |_, _window, cx| {
                    WindowTabRegistry::select_next_tab(cx, handle.window_id());
                }));
            })
        });
        platform_window.on_select_previous_tab({
            let mut cx = cx.to_async();
            Box::new(move || {
                let _ = ignore_window_not_found(handle.update(&mut cx, |_, _window, cx| {
                    WindowTabRegistry::select_previous_tab(cx, handle.window_id())
                }));
            })
        });
        platform_window.on_toggle_tab_bar({
            let mut cx = cx.to_async();
            Box::new(move || {
                let _ = ignore_window_not_found(handle.update(&mut cx, |_, window, cx| {
                    let tab_bar_visible = window.platform_window.tab_bar_visible();
                    WindowTabRegistry::set_visible(cx, tab_bar_visible);
                }));
            })
        });

        if let Some(app_id) = app_id.as_deref().or(cx.default_window_app_id.as_deref()) {
            platform_window.set_app_id(app_id);
        }

        platform_window.map_window().unwrap();

        // Mapping may synchronously change visibility before Window exists to receive callbacks.
        // Initialize from the mapped native state rather than retaining the pre-map hidden state.
        let visibility = platform_window.visibility();
        invalidator.reset_dirty_to_present_epoch(visibility.is_visible());
        record_visibility(handle.window_id().as_u64(), visibility.is_visible());
        #[cfg(feature = "profiler")]
        crate::diagnostics::foreground_profiler::record_window_visibility(
            handle.window_id().as_u64(),
            visibility.is_visible(),
        );

        // Keep explicit application-supplied CSD working; only a requested
        // rounded transparent client window opts into GPUI's managed chrome.
        let managed_client_frame = super::client_frame::ManagedClientFrame::new(
            window_corner_preference,
            window_decorations,
            window_background,
            is_resizable,
        );
        let client_inset = if matches!(
            platform_window.window_decorations(),
            Decorations::Client { .. }
        ) && is_resizable
        {
            let inset = managed_client_frame
                .as_ref()
                .map(|frame| frame.initial_inset())
                .unwrap_or_else(|| platform_window.default_client_inset().unwrap_or(px(8.0)));
            platform_window.set_client_inset(inset);
            Some(inset)
        } else {
            None
        };

        // An unmapped window has no rendered frame yet; its initial geometry is
        // the baseline generation that pointer input may already be interpreted in.
        let initial_epoch = platform_window.content_epoch();
        let committed_scale_factor = platform_window.committed_scale_factor();

        Ok(Window {
            handle,
            invalidator,
            debug_visualization_runtime: Default::default(),
            removed: false,
            platform_window,
            display_id,
            sprite_atlas,
            text_system,
            glyph_executor: cx.background_executor().clone(),
            text_rendering_mode: cx.text_rendering_mode_cell(),
            default_text_style: cx.default_text_style.clone(),
            image_pipeline_config,
            trim_memory_on_hidden: cx.image_pipeline_config().trim_memory_on_hidden,
            rem_size: px(16.),
            rem_size_override_stack: SmallVec::new(),
            viewport_size: content_size,
            viewport_epoch: initial_epoch,
            next_frame_epoch: initial_epoch,
            committed_epoch: initial_epoch,
            committed_scale_factor,
            live_resize_active: false,
            live_resize_image_views: FxHashSet::default(),
            layout_engine: Some(TaffyLayoutEngine::new()),
            root: None,
            element_id_stack: ElementIdStack::default(),
            global_ids: RefCell::new(GlobalIdCache::default()),
            fast_layout: WindowLayout::default(),
            paint_layout_key: None,
            text_style_stack: Default::default(),
            text_style_generation: Cell::new(0),
            rendered_entity_stack: Vec::new(),
            replayed_view_owners: FxHashSet::default(),
            active_column: None,
            rendered_parent: None,
            prebuilt_gaps: FxHashMap::default(),
            recent_view_context: None,
            prebuilt_state_relocations: Default::default(),
            splice_building: false,
            input_dependency_owner: None,
            input_readers: FxHashMap::default(),
            next_input_readers: RefCell::new(FxHashMap::default()),
            checked_scroll_generation: None,
            mounted_scroll_routing: Default::default(),
            viewport_dependent_views: RefCell::new(FxHashSet::default()),
            view_bounds_stack: Vec::new(),
            element_offset_stack: Vec::new(),
            content_mask_stack: Vec::new(),
            visual_content_mask_stack: Vec::new(),
            element_opacity: 1.0,
            scene_animation: None,
            scene_text_raster_scale: 1.0,
            element_visual_transform: ElementVisualTransform::identity(),
            requested_autoscroll: None,
            rendered_frame: Frame::new(DispatchTree::new(cx.keymap.clone(), cx.actions.clone())),
            next_frame: Frame::new(DispatchTree::new(cx.keymap.clone(), cx.actions.clone())),
            element_states: Default::default(),
            presentation_state: PresentationState::default(),
            render_dirty_region: DirtyRegion::empty(),
            animation_dirty_region: Default::default(),
            render_present_mode: PartialPresentMode::FullRedraw,
            render_trim_policy: RetainedResourceTrimPolicy::None,
            backdrop_blur_damage: BackdropBlurDamagePlan::default(),
            force_full_redraw: Cell::new(true),
            force_view_cache_refresh: true,
            idle_render_frames: 0,
            next_frame_callbacks: Default::default(),
            next_hitbox_id: HitboxId(0),
            next_tooltip_id: TooltipId::default(),
            tooltip_bounds: None,
            tooltip_source: None,
            passive_tooltip: None,
            passive_tooltip_binding: Default::default(),
            dirty_views: FxHashSet::default(),
            direct_dirty_views: FxHashSet::default(),
            focus_listeners: SingleSubscriberSet::new(),
            focus_lost_listeners: SingleSubscriberSet::new(),
            default_prevented: true,
            mouse_position,
            pointer_outside: false,
            mouse_hit_test: HitTest::default(),
            modifiers,
            capslock,
            scale_factor,
            bounds_observers: SingleSubscriberSet::new(),
            display_notification_pending: false,
            display_observers: SingleSubscriberSet::new(),
            appearance,
            appearance_observers: SingleSubscriberSet::new(),
            active,
            visibility,
            visibility_observers: SingleSubscriberSet::new(),
            hovered,
            needs_present,
            scene_animation_needs_commit: Cell::new(false),
            last_input_timestamp,
            last_input_modality: InputModality::Mouse,
            active_dirty_to_present_started_at: None,
            touch_gestures: crate::gestures::TouchGestureRecognizer::new(
                cx.platform.gesture_tuning(),
            ),
            long_press_timer: None,
            scroll_hover: Default::default(),
            animation_time: Cell::new(now),
            frame_clock,
            inactive_frame_clock: Rc::new(Cell::new(inactive_frame_clock)),
            frame_clock_state: RefCell::new(FrameClockState::default()),
            refreshing: false,
            dirty_frame_scheduled: false,
            dirty_frame_throttle_pending: false,
            dirty_frame_deferred_pending: false,
            inactive_dirty_frame_retry_interval: None,
            inactive_dirty_redraw_enabled: false,
            async_app,
            frame_watchdog,
            platform_frame_watchdog_task: RefCell::new(None),
            deactivation_trim_task: None,
            frame_throttle: WindowFrameThrottle::default(),
            draw_deadline: None,
            draw_was_degraded: false,
            frame_can_degrade: false,
            recovering_degraded_draw: false,
            degraded_draw_count: 0,
            recovery_full_redraw_count: 0,
            last_generation_stats: FrameGenerationStats::default(),
            dirty_frame_diagnostics,
            pending_list_measured_items: 0,
            has_completed_rendered_frame: false,
            critical_draw_depth: 0,
            inactive_animation_frame_pending,
            last_inactive_animation_frame: Rc::new(Cell::new(None)),
            animation_frame_pending_entities,
            animation_engine,
            animation_engine_frame_driver: Cell::new(None),
            animation_engine_frame_deadline: Rc::new(Cell::new(None)),
            animation_engine_frame_deadline_generation: Rc::new(Cell::new(0)),
            inactive_animation_engine_enabled: false,
            next_scene_animation_id: Cell::new(1 << 31),
            image_animation_deadline_pending: Rc::new(RefCell::new(FxHashMap::default())),
            deadline_invalidation_pending,
            deadline_invalidation_generation,
            image_animation_deadline_generation: Rc::new(Cell::new(0)),
            activation_observers: SingleSubscriberSet::new(),
            focus: None,
            focus_retained_targets: FxHashMap::default(),
            focus_enabled: true,
            pending_input: None,
            pending_modifier: ModifierState::default(),
            pending_input_observers: SingleSubscriberSet::new(),
            prompt: None,
            client_inset,
            managed_client_frame,
            window_control_drag_gesture: TitlebarGesture::default(),
            transparent_caption_enabled: transparent_caption_height.is_some(),
            transparent_caption_height,
            observed_caption_height: None,
            image_cache_stack: Vec::new(),
            animated_image_slots: FxHashMap::default(),
            image_paint_tile_cache: FxHashMap::default(),
            image_paint_live_tiles_scratch: FxHashSet::default(),
            #[cfg(any(feature = "inspector", debug_assertions))]
            inspector: None,
            _metrics_registration: metrics_registration,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TestAppContext;
    use std::time::Instant;

    #[gpui::test]
    fn window_open_sync_performance_sample(cx: &mut TestAppContext) {
        let mut main_samples = Vec::with_capacity(17);
        for _ in 0..17 {
            let isolated = cx.new_app();
            let started_at = Instant::now();
            let _main_window = isolated.update(|app| {
                app.open_window(WindowOptions::default(), |_, cx| cx.new(|_| crate::Empty))
                    .expect("test window should open")
            });
            main_samples.push(started_at.elapsed());
        }

        let _main_window = cx.add_window(|_, _| crate::Empty);
        assert!(cx.read(|app| app.active_window().is_some()));

        let mut samples = Vec::with_capacity(17);
        for _ in 0..17 {
            let started_at = Instant::now();
            let _child_window = cx.update(|app| {
                app.open_window(WindowOptions::default(), |_, cx| cx.new(|_| crate::Empty))
                    .expect("test window should open")
            });
            samples.push(started_at.elapsed());
        }

        samples.sort_unstable();
        main_samples.sort_unstable();
        eprintln!(
            "GPUI_WINDOW_OPEN_SAMPLE main_median_us={} child_median_us={} samples={} active_parent=true",
            main_samples[main_samples.len() / 2].as_micros(),
            samples[samples.len() / 2].as_micros(),
            samples.len(),
        );
    }
}
