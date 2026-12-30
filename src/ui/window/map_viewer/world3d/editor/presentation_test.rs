#![cfg_attr(not(test), allow(unused_imports))]
use super::{ThemeState, World3dEditorInit, World3dEditorView, World3dWorldKey, window_options};
use bedrock_world::{ChunkPos, Dimension};
use gpui::{
    AppContext as _, FrameClock, GpuPowerPreference, RendererBackend,
    RendererFallback, RendererOptions, Timer, Window,
    diagnostics::gpu_owner::{GpuOwnerJobOutcome, metrics_snapshot, samples_since},
};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

fn presents() -> usize {
    let metrics = gpui::diagnostics::performance_metrics::snapshot();
    metrics.direct_present_count + metrics.retained_present_count
}

fn latest_owner_job() -> Option<(u64, u64)> {
    let owner = metrics_snapshot()
        .windows
        .into_iter()
        .find(|owner| owner.window_id.is_some())?;
    let id = owner.owner_id;
    let last = samples_since(id, 0).last().map_or(0, |sample| sample.job_id);
    Some((id, last))
}

fn slowest_percent_fps(sorted_gaps_ms: &[f64]) -> Option<f64> {
    if sorted_gaps_ms.is_empty() {
        return None;
    }
    let count = sorted_gaps_ms.len().div_ceil(100);
    let total_ms: f64 = sorted_gaps_ms[sorted_gaps_ms.len() - count..].iter().sum();
    (total_ms > 0.0).then(|| 1000.0 * count as f64 / total_ms)
}

#[test]
fn slowest_percent_uses_mean_of_slowest_frame_gaps() {
    let mut gaps = vec![10.0; 99];
    gaps.extend([30.0, 50.0]);
    assert_eq!(slowest_percent_fps(&gaps), Some(25.0));
    assert_eq!(slowest_percent_fps(&[10.0, 50.0]), Some(20.0));
    assert_eq!(slowest_percent_fps(&[]), None);
    assert_eq!(slowest_percent_fps(&[0.0]), None);
}

fn report_phase(label: &str, owner: Option<(u64, u64)>, frames: usize, elapsed: Duration) {
    let Some((id, job)) = owner else { return };
    let samples = samples_since(id, job);
    let submitted = samples
        .iter()
        .filter(|sample| sample.outcome == GpuOwnerJobOutcome::Submitted)
        .collect::<Vec<_>>();
    let mut gaps = submitted
        .windows(2)
        .map(|pair| pair[1].completed_at_us.saturating_sub(pair[0].completed_at_us))
        .collect::<Vec<_>>();
    gaps.sort_unstable();
    let fps = frames as f64 / elapsed.as_secs_f64();
    let max_phase = |phase: fn(&gpui::diagnostics::gpu_owner::GpuOwnerJobPhases) -> u64| {
        samples.iter().map(|sample| phase(&sample.phases)).max().unwrap_or(0) as f64 / 1000.
    };
    eprintln!(
        "world3d editor phase={label} fps={fps:.2} gaps={} gap_p95_ms={:.3} gap_max_ms={:.3} camera_max_ms={:.3} resource_max_ms={:.3} buffer_max_ms={:.3} command_max_ms={:.3} submit_max_ms={:.3}",
        gaps.len(),
        *gaps.get(gaps.len() * 95 / 100).unwrap_or(&0) as f64 / 1000.,
        *gaps.last().unwrap_or(&0) as f64 / 1000.,
        max_phase(|p| p.extension_camera_cull_us),
        max_phase(|p| p.extension_resource_sync_us),
        max_phase(|p| p.extension_buffer_encode_us),
        max_phase(|p| p.extension_command_encode_us),
        max_phase(|p| p.backend_submit_us),
    );
}

fn published_frustum_sections(
    editor: &World3dEditorView,
    window: &Window,
) -> BTreeSet<(ChunkPos, i32)> {
    let (_, _, width, height) = editor.stage_rect(window);
    let camera = editor.navigation.camera();
    let view_projection = camera
        .gpu_camera([0; 3])
        .view_projection(width / height)
        .unwrap();
    let center_x = (camera.position[0] / 16.0).floor() as i32;
    let center_z = (camera.position[2] / 16.0).floor() as i32;
    editor
        .chunk_meshes
        .iter()
        .filter_map(|(&key, section)| {
            let (pos, _) = key;
            if editor.dirty_sections.contains(&key)
                || !super::super::chunk_range::contains(
                    i64::from(pos.x) - i64::from(center_x),
                    i64::from(pos.z) - i64::from(center_z),
                    editor.view_radius,
                )
            {
                return None;
            }
            let bounds = section.mesh.bounds()?;
            let mut outside_all_corners = [true; 6];
            for x in [bounds.min.x, bounds.max.x] {
                for y in [bounds.min.y, bounds.max.y] {
                    for z in [bounds.min.z, bounds.max.z] {
                        let [x, y, z, w] = view_projection.transform4([
                            x + section.origin[0] as f32,
                            y + section.origin[1] as f32,
                            z + section.origin[2] as f32,
                            1.0,
                        ]);
                        for (outside, plane) in outside_all_corners
                            .iter_mut()
                            .zip([w + x, w - x, w + y, w - y, z, w - z])
                        {
                            *outside &= plane < 0.0;
                        }
                    }
                }
            }
            outside_all_corners.into_iter().all(|outside| !outside).then_some(key)
        })
        .collect()
}

/// Run with --world3d-ui-smoke --streaming on the native event loop.
/// The Rust test dispatcher cannot drive a Windows presentation surface.
#[cfg(debug_assertions)]
fn streaming_editor_presents_while_moving() {
    let world_path = PathBuf::from(
        std::env::var_os("BMCBL_WORLD3D_TEST_WORLD").expect("readable Bedrock world"),
    );
    let package_roots = std::env::var_os("BMCBL_WORLD3D_TEST_PACKAGE")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    let view_radius = std::env::var("BMCBL_WORLD3D_TEST_RADIUS").map_or(64, |value| {
        value.parse::<i32>().expect("valid benchmark view radius")
    });
    assert!((1..=super::WORLD3D_MAX_VIEW_RADIUS).contains(&view_radius));
    use super::super::rendering::LightingMode;
    let backend = match std::env::var("BMCBL_WORLD3D_TEST_BACKEND").as_deref() {
        Ok("dx12") => RendererBackend::NovaDx12,
        Ok("dx11") | Err(_) => RendererBackend::NovaDx11,
        other => panic!("invalid backend {other:?}"),
    };
    let lighting = match std::env::var("BMCBL_WORLD3D_TEST_LIGHTING").as_deref() {
        Ok("vanilla") => LightingMode::Vanilla,
        Ok("vibrant") => LightingMode::VibrantPreview,
        Ok("night") | Err(_) => LightingMode::NightVision,
        other => panic!("invalid lighting {other:?}"),
    };
    let settle = std::env::var_os("BMCBL_WORLD3D_TEST_SETTLE").is_some();
    if std::env::var_os("GPUI_3D_GPU_TIMESTAMPS").is_some() {
        tracing_subscriber::fmt()
            .with_env_filter("gpui_3d::gpu_submission_trace=trace")
            .with_ansi(false)
            .without_time()
            .try_init()
            .expect("install GPU timing logger");
    }
    let init = World3dEditorInit {
        world_key: World3dWorldKey::from_path(&world_path),
        world_path,
        world_name: "World3D streaming benchmark".into(),
        dimension: Dimension::Overworld,
        spawn: Some([-190.5, 103.6, 144.5]),
        spawn_source: "fixed benchmark camera".into(),
        package_roots,
        owner: None,
        initial_target: None,
        initial_selection: None,
        view_radius,
    };
    let measured = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&measured);
    gpui_platform::application_with_renderer_options(RendererOptions {
        backend,
        fallback: RendererFallback::Disabled,
        power_preference: GpuPowerPreference::HighPerformance,
        frame_metrics: true,
        ..RendererOptions::default()
    })
    .with_assets(crate::assets::asset_source::AppAssets)
    .with_platform_default_font(gpui::DefaultFontConfig::system_family("Microsoft YaHei UI"))
    .run(move |cx| {
        crate::utils::ui_thread::mark_event_loop_thread();
        let mut i18n = crate::ui::state::i18n::I18n::new();
        i18n.set_locale(crate::i18n::Locale::ZhCn);
        assert!(i18n.clone().register_global().is_ok());
        cx.set_global(i18n);
        cx.set_global(ThemeState::default());
        crate::ui::components::input::init(cx);
        let options = window_options(cx, "World3D streaming benchmark".into());
        let handle = cx
            .open_window(options, move |window, cx| {
                window.set_frame_clock(FrameClock::fixed_fps(120).unwrap());
                cx.new(|cx| {
                    let mut editor = World3dEditorView::new(init, window, cx);
                    editor.set_lighting_mode(lighting, cx);
                    editor.render_settings.resolution_scale = 1.0;
                    editor.camera.view_distance = ((view_radius + 1) * 16).max(320) as f32;
                    editor.camera.speed = 60.0;
                    editor.navigation.set_camera(editor.camera);
                    editor.navigation.script_input(None, |_| {});
                    editor.request_view_update(true, cx);
                    editor
                })
            })
            .expect("open native 3D editor");
        cx.activate(true);
        cx.spawn(async move |cx| {
            let warming = Instant::now();
            let deadline = warming + Duration::from_secs(if settle { 600 } else { 120 });
            let mut next_log = warming;
            let mut loading = None;
            loop {
                let ready = cx
                    .update(|cx| {
                        handle.update(cx, |editor, window, _| {
                            let status = &editor.worker_status;
                            if loading.is_none() && editor.scene_view.is_some() && !editor.chunk_meshes.is_empty() {
                                loading = Some((Instant::now(), latest_owner_job(), presents()));
                            }
                            let ready = editor.chunk_meshes.len() >= 1056 && editor.scene_view.is_some()
                                && (!settle || (status.stream_idle && status.radius == view_radius
                                    && status.generation == editor.stream_generation
                                    && editor.dirty_sections.is_empty() && !editor.stream_scene_pending));
                            if ready || Instant::now() >= next_log {
                                next_log = Instant::now() + Duration::from_secs(15);
                                let camera = editor.navigation.camera();
                                let center = (camera.position[2] / 16.).floor() as i32;
                                let reach = editor.chunk_meshes.keys().map(|(p, _)| center - p.z).max().unwrap_or(0);
                                eprintln!("world3d window ready={ready} elapsed={:.2} backend={backend:?} mode={lighting:?} radius={view_radius} far={} forward={reach} stage={:?} scale={} columns={} meshed={} sections={} failed={} idle={} pending={} generation={}/{}",
                                    warming.elapsed().as_secs_f64(), camera.view_distance, editor.stage_rect(window),
                                    editor.render_settings.resolution_scale, status.loaded_chunks, status.meshed_chunks,
                                    editor.chunk_meshes.len(), status.failed_chunks, status.stream_idle,
                                    editor.dirty_sections.len(), status.generation, editor.stream_generation);
                            }
                            ready
                        })
                    })
                    .unwrap()
                    .unwrap();
                if ready {
                    break;
                }
                if Instant::now() >= deadline {
                    eprintln!("world3d window warmup timeout");
                    cx.update(|cx| cx.quit()).unwrap();
                    return;
                }
                Timer::after(Duration::from_millis(50)).await;
            }
            if let Some((start, owner, frames)) = loading {
                report_phase("loading", owner, presents().saturating_sub(frames), start.elapsed());
            }
            let idle_owner = latest_owner_job();
            let idle_frames = presents();
            let idle = Instant::now();
            Timer::after(Duration::from_secs(3)).await;
            report_phase("idle", idle_owner, presents() - idle_frames, idle.elapsed());
            eprintln!("world3d window movement_begin");
            let owner = latest_owner_job();
            let baseline = presents();
            let start = Instant::now();
            let (sections, initial_position, initial_scene) = cx
                .update(|cx| {
                    handle.update(cx, |editor, _, cx| {
                        // Strafe on the horizontal plane while the camera
                        // keeps looking down at the world.
                        editor.navigation.script_input(Some("d"), |_| {});
                        cx.notify();
                        (
                            editor.chunk_meshes.len(),
                            editor.navigation.camera().position,
                            editor.scene_view.as_ref().map(|view| view.scene().version()),
                        )
                    })
                })
                .unwrap()
                .unwrap();
            Timer::after(Duration::from_secs(1)).await;
            report_phase("move_start", owner, presents() - baseline, start.elapsed());
            let steady_owner = latest_owner_job();
            let steady_frames = presents();
            let steady = Instant::now();
            // Motion clamps very long frame deltas. Follow the same route even when
            // a stall means the camera needs longer than eight seconds.
            Timer::after(Duration::from_secs(8).saturating_sub(start.elapsed())).await;
            while start.elapsed() < Duration::from_secs(30) {
                let x = cx.update(|cx| handle.update(cx, |editor, _, _| {
                    editor.navigation.camera().position[0]
                })).unwrap().unwrap();
                if x - initial_position[0] >= 479.0 {
                    break;
                }
                Timer::after(Duration::from_millis(8)).await;
            }
            let fps = presents().saturating_sub(baseline) as f64 / start.elapsed().as_secs_f64();
            report_phase(
                "move_steady", steady_owner, presents() - steady_frames, steady.elapsed(),
            );
            let (end_sections, end_position, latest_scene, at_arrival, first_meshes) = cx
                .update(|cx| {
                    handle.update(cx, |editor, window, cx| {
                        editor.navigation.script_input(None, |_| {});
                        editor.stop_navigation(cx);
                        (
                            editor.chunk_meshes.len(),
                            editor.navigation.camera().position,
                            editor.scene_view.as_ref().map(|view| view.scene().version()),
                            published_frustum_sections(editor, window),
                            editor.worker_status.meshed_chunks,
                        )
                    })
                })
                .unwrap()
                .unwrap();
            eprintln!("world3d window movement_end");
            let mut gaps = Vec::new();
            if let Some((id, baseline)) = owner {
                let mut previous = None;
                for sample in samples_since(id, baseline)
                    .iter()
                    .filter(|sample| sample.outcome == GpuOwnerJobOutcome::Submitted)
                {
                    let p = &sample.phases;
                    eprintln!("world3d window sample id={} start={} end={} kind={:?} wait={} fence={} sync={} buffer={} encode={} submit={} merged={} queue={} main_ns={}",
                        sample.job_id, sample.started_at_us, sample.completed_at_us, sample.kind,
                        sample.owner_blocking_wait_us, p.fence_wait_us, p.extension_resource_sync_us,
                        p.extension_buffer_encode_us, p.extension_command_encode_us, p.backend_submit_us,
                        sample.coalesced_count, sample.queue_wait_us.unwrap_or(0), sample.completed_main_pass_ns.unwrap_or(0));
                    if let Some(previous) = previous {
                        gaps.push(sample.completed_at_us.saturating_sub(previous) as f64 / 1000.);
                    }
                    previous = Some(sample.completed_at_us);
                }
            }
            gaps.sort_unstable_by(f64::total_cmp);
            let p99 = gaps.get(gaps.len().saturating_mul(99) / 100).copied();
            let low_fps = slowest_percent_fps(&gaps);
            let distance = end_position[0] - initial_position[0];
            let horizontal = end_position[1..] == initial_position[1..];
            let published = initial_scene != latest_scene;
            eprintln!(
                "world3d editor streaming radius={view_radius} fps={fps:.2} submitted_gap_1pct_low_fps={low_fps:?} submitted_gap_p99_ms={p99:?} sections={sections}->{end_sections} moved_x={distance:.1} height={:.1}->{:.1} published={published}",
                initial_position[1], end_position[1],
            );
            // Compare the same pose as more work completes, so rear sections and
            // already-evicted columns can't inflate the arrival coverage.
            Timer::after(Duration::from_secs(6)).await;
            let (after_wait, settled_meshes) = cx
                .update(|cx| {
                    handle.update(cx, |editor, window, _| {
                        (published_frustum_sections(editor, window), editor.worker_status.meshed_chunks)
                    })
                })
                .unwrap()
                .unwrap();
            let still_present = at_arrival.intersection(&after_wait).count();
            eprintln!(
                "world3d editor frustum arrival={} after_6s={} later={} removed={} meshed_columns={} -> {}",
                at_arrival.len(), after_wait.len(), after_wait.difference(&at_arrival).count(),
                at_arrival.len() - still_present, first_meshes, settled_meshes,
            );
            let turn_owner = latest_owner_job();
            let turn_frames = presents();
            let turn = Instant::now();
            for _ in 0..60 {
                cx.update(|cx| {
                    handle.update(cx, |editor, _, cx| {
                        editor.navigation.script_input(None, |camera| camera.rotate_look(0.012, 0.));
                        cx.notify();
                    })
                })
                .unwrap()
                .unwrap();
                Timer::after(Duration::from_millis(16)).await;
            }
            report_phase("turn_in_place", turn_owner, presents() - turn_frames, turn.elapsed());
            let expected_distance = 60.0 * start.elapsed().as_secs_f64().min(8.0);
            let valid = fps > 0.0
                && (distance - expected_distance).abs() <= 12.0
                && horizontal && sections >= 1056 && published;
            let enforce = std::env::var_os("BMCBL_WORLD3D_TEST_ENFORCE_GATE").is_some();
            observed.store(
                valid && (!enforce || (fps >= 120.0 && p99.is_some_and(|gap| gap <= 8.33))),
                Ordering::Release,
            );
            cx.update(|cx| cx.quit()).unwrap();
        })
        .detach();
    });
    assert!(
        measured.load(Ordering::Acquire),
        "editor streaming acceptance failed"
    );
}


/// Native interactive regression fixture for the actual editor Render/input path.
/// The normal Rust test runner uses a synthetic GPUI dispatcher, which cannot
/// create the real Windows HWND reliably. Invoke the Debug application directly:
///
///   target/debug/BMCBL.exe --world3d-ui-smoke
///
/// This only opens a temporary, synthetic world; it bypasses launcher startup,
/// user accounts, file associations and persisted preferences. No Release entry.
#[cfg(debug_assertions)]
pub(crate) fn native_interaction_fixture() -> anyhow::Result<()> {
    if std::env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("--streaming")) {
        streaming_editor_presents_while_moving();
        return Ok(());
    }
    use super::{World3dSelection, World3dTool};
    use crate::ui::state::i18n::I18n;
    use bedrock_world::world::{CreateOptions, FlatWorldPlan};
    let two_d=std::env::args_os().nth(2).as_deref()==Some(std::ffi::OsStr::new("--2d"));
    if two_d {
        let sandbox=PathBuf::from(std::env::var_os("BMCBL_EDIT_TEST_PROFILE").ok_or_else(||anyhow::anyhow!("isolated test profile required"))?);
        anyhow::ensure!(sandbox.join("edit-probe-only.marker").is_file() && std::env::var_os("APPDATA").as_deref()==Some(sandbox.as_os_str()),"refuse non-isolated profile");
        crate::tasks::runtime::initialize_app_runtime()?;
    }
    let temporary = tempfile::tempdir()?;
    let world_path = temporary.path().join("world");
    let mut create_options = CreateOptions::new("3D smoke fixture", 1);
    create_options.last_opened_with_version = Some([1,26,40,5,0]);
    FlatWorldPlan::parse(7, 7, "stone*2, dirt*2, grass_block*1")?
        .create_new(&world_path, create_options)?;
    let pack=world_path.join("behavior_packs/test");
    std::fs::create_dir_all(pack.join("blocks"))?;
    let uuid="12345678-1234-1234-1234-123456789abc";
    std::fs::write(pack.join("manifest.json"),serde_json::json!({"header":{"uuid":uuid,"version":[1,0,0]},"modules":[{"type":"data"}]}).to_string())?;
    std::fs::write(pack.join("blocks/lamp.json"),serde_json::json!({"minecraft:block":{"description":{"identifier":"smoke:lantern","states":{"smoke:lit":[false,true]}}}}).to_string())?;
    std::fs::write(world_path.join("world_behavior_packs.json"),serde_json::json!([{"pack_id":uuid,"version":[1,0,0]}]).to_string())?;
    let resource=world_path.join("resource_packs/test");
    std::fs::create_dir_all(resource.join("texts"))?;
    let resource_uuid="12345678-1234-1234-1234-123456789abd";
    std::fs::write(resource.join("manifest.json"),serde_json::json!({"header":{"uuid":resource_uuid,"version":[1,0,0]},"modules":[{"type":"resources"}]}).to_string())?;
    std::fs::write(resource.join("texts/zh_CN.lang"),"tile.smoke:lantern.name=测试灯笼\n")?;
    std::fs::write(resource.join("texts/en_US.lang"),"tile.smoke:lantern.name=Smoke Lantern\n")?;
    std::fs::write(world_path.join("world_resource_packs.json"),serde_json::json!([{"pack_id":resource_uuid,"version":[1,0,0]}]).to_string())?;
    let selection = World3dSelection::from_corners(
        Dimension::Overworld, [2,-60,2], [11,-53,11]
    );
    let init = World3dEditorInit {
        world_key: World3dWorldKey::from_path(&world_path),
        world_path,
        world_name: "3D interaction smoke".into(),
        dimension: Dimension::Overworld,
        spawn: Some([8.5,-49.,18.5]),
        spawn_source: "isolated fixture".to_string(),
        package_roots: std::env::var_os("BMCBL_WORLD3D_TEST_PACKAGE").map(PathBuf::from).into_iter().collect(),
        owner: None,
        initial_target: None,
        initial_selection: Some(selection),
        view_radius: 5,
    };
    let opened = Arc::new(AtomicBool::new(false));
    let result = Arc::clone(&opened);
    gpui_platform::application_with_renderer_options(RendererOptions {
        backend: RendererBackend::NovaDx11,
        fallback: RendererFallback::Disabled,
        power_preference: GpuPowerPreference::HighPerformance,
        ..RendererOptions::default()
    })
    .with_assets(crate::assets::asset_source::AppAssets)
    .with_platform_default_font(gpui::DefaultFontConfig::system_family("Microsoft YaHei UI"))
    .run(move |cx| {
        crate::utils::ui_thread::mark_event_loop_thread();
        let mut i18n = I18n::new();
        i18n.set_locale(crate::i18n::Locale::ZhCn);
        assert!(i18n.clone().register_global().is_ok());
        cx.set_global(i18n);
        cx.set_global(ThemeState::default());
        crate::ui::components::input::init(cx);
        if std::env::var_os("BMCBL_WORLD3D_TEST_TRACE_KEYS").is_some(){
            cx.intercept_keystrokes(|event,_,_|eprintln!("fixture key: {}",event.keystroke.key)).detach();
        }
        if two_d {
            // The linked 3D window is a production RootView. Supply only its
            // ordinary empty application state; don't run launcher startup or
            // touch real user configuration just to exercise a test editor.
            cx.set_global(crate::ui::window::debug::DebugState::default());
            cx.default_global::<crate::ui::state::diagnostics::DiagnosticsState>();
            cx.default_global::<crate::ui::components::toast::ToastState>();
            cx.set_global(crate::ui::components::dropdown::DropdownOverlayState::default());
            cx.set_global(crate::ui::state::agreement::AgreementState::default());
            cx.set_global(crate::ui::state::launch_prereq::LaunchPrereqState::default());
            cx.set_global(crate::ui::overlays::storage_migration::StorageMigrationState::new(None));
            cx.set_global(crate::ui::views::download::state::DownloadPageState::default());
            cx.set_global(crate::ui::state::local_versions::LocalVersionsState::default());
            let mut launcher=crate::ui::state::launcher::LauncherState::default();
            if let Some(path)=init.package_roots.first(){launcher.package_path=path.to_string_lossy().as_ref().into();}
            cx.set_global(launcher);
            super::super::super::init(cx);
            let title=gpui::SharedString::from("2D material smoke");
            let options=window_options(cx,title.clone());
            let path=init.world_path.clone();
            let window=cx.open_window(options,move|window,cx|{
                let view=super::super::super::studio::native_material_fixture(path.clone(),window,cx);
                window.set_title(&title);
                window.on_window_should_close(cx,move|_,cx|{
                    if let Ok(world)=bedrock_world::World::open(&path,bedrock_world::world::OpenOptions{read_only:true,..Default::default()}){
                        let records=world.block_states(Dimension::Overworld,[bedrock_world::BlockPos{x:2,y:-60,z:2},bedrock_world::BlockPos{x:5,y:-60,z:5},bedrock_world::BlockPos{x:6,y:-60,z:6}]);
                        eprintln!("2D fixture final states: {records:?}");
                    }
                    cx.quit();true
                });
                window.activate_window();view
            });
            match window{Ok(_)=>result.store(true,Ordering::Release),Err(error)=>{eprintln!("2D smoke window: {error:#}");cx.quit();}}
            cx.activate(true);
            return;
        }
        let title = gpui::SharedString::from("BMCBL - 3D interaction smoke");
        let options = window_options(cx, title.clone());
        let window = cx.open_window(options, move |window, cx| {
            window.set_title(&title);
            window.on_window_should_close(cx, |_, cx| {
                cx.quit();
                true
            });
            let view = cx.new(|cx| {
                let mut editor = World3dEditorView::new(init, window, cx);
                editor.tool = World3dTool::Select;
                editor.camera.frame_selection(&selection);
                editor.navigation.set_camera(editor.camera);
                editor.update_target_scene();
                editor.request_view_update(true, cx);
                editor
            });
            window.activate_window();
            view
        });
        match window {
            Ok(_) => result.store(true, Ordering::Release),
            Err(error) => { eprintln!("3D smoke window: {error:#}"); cx.quit(); }
        }
        cx.activate(true);
    });
    anyhow::ensure!(opened.load(Ordering::Acquire), "3D fixture window did not open");
    Ok(())
}
