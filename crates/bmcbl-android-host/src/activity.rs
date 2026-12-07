use super::{ANativeWindow_fromSurface, log, preview::Preview};
use gpui::{AppContext, Application, DevicePixels, WindowOptions, size};
use gpui_android::{AndroidPlatform, AndroidWindow, Looper, NativeWindow, install_platform};
use jni::{
    JNIEnv, JavaVM,
    objects::{GlobalRef, JFloatArray, JObject, JObjectArray, JString, JValue},
    sys::{jboolean, jfloat, jint, jlong, jstring},
};
use std::{
    cell::RefCell,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    ptr::NonNull,
    rc::Rc,
    sync::Arc,
};

struct JavaLooper {
    vm: JavaVM,
    activity: GlobalRef,
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeAnimationPreference(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    enabled: jboolean,
) {
    #[cfg(feature = "app-ui")]
    bmcbl::android::set_system_animations_enabled(enabled != 0);
    #[cfg(not(feature = "app-ui"))]
    let _ = enabled;
}
#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeSystemLocales(
    mut env: JNIEnv<'_>,
    _: JObject<'_>,
    language_tags: JString<'_>,
) {
    #[cfg(feature = "app-ui")]
    guarded((), || {
        if let Ok(tags) = env.get_string(&language_tags) {
            bmcbl::android::set_system_language(&String::from(tags));
        }
    });
    #[cfg(not(feature = "app-ui"))]
    let _ = (&mut env, language_tags);
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeContentInsets(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    top: jfloat,
    right: jfloat,
    bottom: jfloat,
    left: jfloat,
) {
    #[cfg(feature = "app-ui")]
    guarded((), || bmcbl::android::set_system_content_insets(top, right, bottom, left));
    #[cfg(not(feature = "app-ui"))]
    let _ = (top, right, bottom, left);
}

impl JavaLooper {
    fn object_call(&self, method: &'static str, text: &str) {
        let result = self.vm.attach_current_thread().and_then(|mut env| {
            let text = env.new_string(text)?;
            env.call_method(
                self.activity.as_obj(),
                method,
                "(Ljava/lang/String;)V",
                &[JValue::Object(&text)],
            )?;
            Ok(())
        });
        if let Err(error) = result {
            log(6, &format!("Android looper {method}: {error}"));
        }
    }

    fn call(&self, method: &'static str) {
        let result = self.vm.attach_current_thread().and_then(|mut env| {
            env.call_method(self.activity.as_obj(), method, "()V", &[])?;
            Ok(())
        });
        if let Err(error) = result {
            log(6, &format!("Android looper {method}: {error}"));
        }
    }
}
impl Looper for JavaLooper {
    fn diagnostic(&self, error: bool, message: &str) {
        log(if error { 6 } else { 4 }, message);
    }
    fn schedule_tasks(&self) {
        self.call("queueNativeWork");
    }
    fn schedule_frame(&self) {
        self.call("queueNativeFrame");
    }
    fn finish(&self) {
        self.call("queueNativeFinish");
    }
    fn open_url(&self, url: &str) {
        self.object_call("openExternalUrl", url);
    }
    fn write_clipboard(&self, text: &str) {
        self.object_call("writeClipText", text);
    }
    fn open_document_picker(&self, multiple: bool, extensions: &[&str]) -> anyhow::Result<()> {
        let mut env = self.vm.attach_current_thread()?;
        env.with_local_frame(8, |env| {
            let values = env.new_object_array(extensions.len().try_into()?, "java/lang/String", JObject::null())?;
            for (index, extension) in extensions.iter().enumerate() {
                let value = env.auto_local(env.new_string(extension)?);
                env.set_object_array_element(&values, index as i32, &value)?;
            }
            env.call_method(
                self.activity.as_obj(),
                "queueDocumentPicker",
                "(Z[Ljava/lang/String;)V",
                &[JValue::Bool(u8::from(multiple)), JValue::Object(values.as_ref())],
            )?;
            Ok(())
        })
    }
    fn open_installed_application(&self, application_id: &str) -> anyhow::Result<bool> {
        let mut env = self.vm.attach_current_thread()?;
        env.with_local_frame(4, |env| {
            let app_id = env.new_string(application_id)?;
            Ok(env.call_method(self.activity.as_obj(), "openInstalledApplication",
                "(Ljava/lang/String;)Z", &[JValue::Object(app_id.as_ref())])?.z()?)
        })
    }
    fn create_document(&self, source: &std::path::Path, name: &str, mime: &str) -> anyhow::Result<()> {
        let mut env = self.vm.attach_current_thread()?;
        env.with_local_frame(6, |env| {
            let source = env.new_string(source.to_str().ok_or_else(|| anyhow::anyhow!("non-UTF-8 export path"))?)?;
            let name = env.new_string(name)?;
            let mime = env.new_string(mime)?;
            env.call_method(
                self.activity.as_obj(), "queueDocumentExport",
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
                &[JValue::Object(source.as_ref()), JValue::Object(name.as_ref()), JValue::Object(mime.as_ref())],
            )?;
            Ok(())
        })
    }
    fn read_clipboard(&self) -> Option<String> {
        let mut env = self.vm.attach_current_thread().ok()?;
        let value = env
            .call_method(
                self.activity.as_obj(),
                "readClipText",
                "()Ljava/lang/String;",
                &[],
            )
            .ok()?
            .l()
            .ok()?;
        if value.is_null() {
            return None;
        }
        let string = JString::from(value);
        let result = env.get_string(&string).ok().map(String::from);
        result
    }
}

struct Session {
    _app: Application,
    #[cfg(feature = "app-ui")]
    real_app: bool,
    platform: Rc<AndroidPlatform>,
}
thread_local! { static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) }; }
fn start_ui(files: &std::path::Path, tools_preview: bool, backend: gpui::RendererBackend) -> anyhow::Result<Application> {
    #[cfg(feature = "app-ui")]
    if !tools_preview {
        let app = bmcbl::android::start(files)?;
        log(4, "BMCBL main UI initialized");
        return Ok(app);
    }
    let _ = (files, tools_preview);
    let app = gpui_platform::application();
    app.run_on_android(move |cx| {
        if let Err(error) = cx.open_window(WindowOptions::default(), |_, cx| cx.new(|cx| Preview::new(cx, backend))) {
            log(6, &format!("GPUI open window: {error:#}"));
        }
    });
    Ok(app)
}

fn platform() -> Option<Rc<AndroidPlatform>> {
    SESSION.with(|s| s.borrow().as_ref().map(|s| s.platform.clone()))
}
fn window() -> Option<Rc<AndroidWindow>> {
    platform()?.window()
}
fn guarded<T: Copy>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|panic| {
        let message = panic.downcast_ref::<String>().map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied()).unwrap_or("unknown panic");
        log(6, &format!("GPUI Activity callback panicked: {message}"));
        fallback
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeSurface(
    mut env: JNIEnv<'_>,
    activity: JObject<'_>,
    surface: JObject<'_>,
    width: jint,
    height: jint,
    scale: jfloat,
    files: JString<'_>,
    tools_preview: jboolean,
    dark: jboolean,
    gles: jboolean,
) -> jboolean {
    static PANIC_LOG: std::sync::Once = std::sync::Once::new();
    PANIC_LOG.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            if let Some(location) = panic.location() {
                log(6, &format!("GPUI panic at {}:{}", location.file(), location.line()));
            }
            previous(panic);
        }));
    });
    guarded(0, || {
        let result = (|| -> anyhow::Result<()> {
            anyhow::ensure!(
                width > 0 && height > 0 && scale.is_finite() && scale > 0.,
                "invalid Android surface geometry"
            );
            #[cfg(feature = "app-ui")]
            bmcbl::android::set_surface_size(width as f32 / scale, height as f32 / scale);
            let extent = size(DevicePixels(width), DevicePixels(height));
            if let Some(w) = window()
                && w.has_surface()
            {
                w.geometry_changed(extent, scale);
                return Ok(());
            }
            // SAFETY: both JNI handles are live local references on the Activity thread.
            let raw = unsafe {
                ANativeWindow_fromSurface(
                    env.get_raw().cast::<c_void>(),
                    surface.as_raw().cast::<c_void>(),
                )
            };
            let raw =
                NonNull::new(raw).ok_or_else(|| anyhow::anyhow!("Surface has no ANativeWindow"))?;
            // SAFETY: ANativeWindow_fromSurface returns one owned native window reference.
            let native = unsafe { NativeWindow::from_owned(raw) };
            if let Some(w) = window() {
                return w.attach(native, extent, scale);
            }
            #[cfg(feature = "app-ui")]
            if tools_preview == 0 {
                let context = env.call_method(&activity, "getApplicationContext", "()Landroid/content/Context;", &[])?.l()?;
                bmcbl::android::install_credentials(Box::new(super::credentials::Store::new(&mut env, &context)?));
                bmcbl::android::packages::install_reader(Box::new(super::packages::Packages::new(&mut env, &context)?));
                rustls_platform_verifier::android::init_with_env(&mut env, context)?;
            }
            let files = PathBuf::from(String::from(env.get_string(&files)?));
            let looper = Arc::new(JavaLooper {
                vm: env.get_java_vm()?,
                activity: env.new_global_ref(activity)?,
            });
            let backend = if gles != 0 {
                gpui::RendererBackend::NovaOpenGl
            } else {
                gpui::RendererBackend::NovaVulkan
            };
            let platform = AndroidPlatform::new(looper, native, extent, scale, files.clone(), backend);
            platform.set_system_dark_mode(dark != 0);
            install_platform(&platform);
            let app = start_ui(&files, tools_preview != 0, backend)?;
            anyhow::ensure!(platform.window().is_some(), "GPUI window was not created");
            SESSION.with(|s| {
                s.replace(Some(Session {
                    _app: app,
                    #[cfg(feature = "app-ui")]
                    real_app: tools_preview == 0,
                    platform,
                }))
            });
            Ok(())
        })();
        match result {
            Ok(()) => 1,
            Err(e) => {
                log(6, &format!("GPUI surface: {e:#}"));
                0
            }
        }
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeWork(_: JNIEnv<'_>, _: JObject<'_>) {
    guarded((), || {
        if let Some(p) = platform() {
            p.run_tasks();
        }
    });
}
#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeFrame(_: JNIEnv<'_>, _: JObject<'_>) {
    guarded((), || {
        if let Some(w) = window() {
            w.on_vsync();
        }
    });
}
#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeDetach(_: JNIEnv<'_>, _: JObject<'_>) {
    guarded((), || {
        if let Some(w) = window() {
            w.detach();
        }
    });
}
#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeDestroy(
    _: JNIEnv<'_>,
    _: JObject<'_>,
) {
    guarded((), || {
        #[cfg(feature = "app-ui")]
        if SESSION.with(|s| s.borrow().as_ref().is_some_and(|session| session.real_app)) {
            bmcbl::android::flush_settings();
        }
        let old = SESSION.with(|s| s.borrow_mut().take());
        if let Some(s) = old {
            s.platform.shutdown();
        }
    });
}
#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeVisibility(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    visible: jboolean,
) {
    guarded((), || {
        if let Some(w) = window() {
            w.visible(visible != 0 && w.has_surface());
        }
    });
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeFocus(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    focused: jboolean,
) {
    guarded((), || {
        if let Some(w) = window() {
            w.focused(focused != 0);
        }
    });
}
#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeTouch(
    _: JNIEnv<'_>,
    _: JObject<'_>,
    id: jint,
    phase: jint,
    x: jfloat,
    y: jfloat,
    pressure: jfloat,
) {
    guarded((), || {
        if let Some(w) = window() {
            w.touch(id as u64, phase, x, y, pressure);
        }
    });
}
#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeTouchMoves(
    env: JNIEnv<'_>,
    _: JObject<'_>,
    contacts: JFloatArray<'_>,
    count: jint,
) {
    const MAX_CONTACTS: usize = 32;
    guarded((), || {
        let Ok(count) = usize::try_from(count) else {
            return;
        };
        if !(2..=MAX_CONTACTS).contains(&count) || contacts.is_null() {
            return;
        }
        let Some(window) = window() else {
            return;
        };
        let mut samples = [0.0; 4 * MAX_CONTACTS];
        let samples = &mut samples[..4 * count];
        if env.get_array_length(&contacts).unwrap_or_default() < samples.len() as jint
            || env.get_float_array_region(&contacts, 0, samples).is_err()
        {
            return;
        }
        for sample in samples.chunks_exact(4) {
            let [id, x, y, pressure] = [sample[0], sample[1], sample[2], sample[3]];
            if (0.0..MAX_CONTACTS as f32).contains(&id) && id.fract() == 0.0 {
                window.touch(id as u64, 1, x, y, pressure);
            }
        }
    });
}
#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeHasInput(
    _: JNIEnv<'_>,
    _: JObject<'_>,
) -> jboolean {
    guarded(0, || u8::from(window().is_some_and(|w| w.has_input())))
}
#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeSelection(
    _: JNIEnv<'_>,
    _: JObject<'_>,
) -> jlong {
    guarded(-1, || {
        window()
            .and_then(|w| w.with_input(|h| h.selected_text_range(false)).flatten())
            .and_then(|s| {
                let start = u32::try_from(s.range.start).ok()?;
                let end = u32::try_from(s.range.end).ok()?;
                Some(((u64::from(start) << 32) | u64::from(end)) as i64)
            })
            .unwrap_or(-1)
    })
}
#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeDocuments(
    mut env: JNIEnv<'_>,
    _: JObject<'_>,
    paths: JObjectArray<'_>,
    error: JString<'_>,
) {
    guarded((), || {
        let Some(platform) = platform() else {
            return;
        };
        let outcome = (|| -> anyhow::Result<Option<Vec<PathBuf>>> {
            if !error.is_null() {
                anyhow::bail!("{}", String::from(env.get_string(&error)?));
            }
            if paths.is_null() {
                return Ok(None);
            }
            let len = env.get_array_length(&paths)?;
            anyhow::ensure!((1..=32).contains(&len), "invalid document selection size");
            let mut result = Vec::with_capacity(len as usize);
            for i in 0..len {
                let path = JString::from(env.get_object_array_element(&paths, i)?);
                let path = PathBuf::from(String::from(env.get_string(&path)?));
                result.push(path);
            }
            Ok(Some(result))
        })();
        platform.documents_selected(outcome);
    });
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeMarked(
    _: JNIEnv<'_>,
    _: JObject<'_>,
) -> jlong {
    guarded(-1, || {
        window()
            .and_then(|w| w.with_input(|h| h.marked_text_range()).flatten())
            .and_then(|r| {
                let start = u32::try_from(r.start).ok()?;
                let end = u32::try_from(r.end).ok()?;
                Some(((u64::from(start) << 32) | u64::from(end)) as i64)
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeText(
    env: JNIEnv<'_>,
    _: JObject<'_>,
    start: jint,
    end: jint,
) -> jstring {
    guarded(std::ptr::null_mut(), || {
        let value = window()
            .and_then(|w| {
                w.with_input(|h| {
                    h.text_for_range(
                        start.max(0) as usize..end.max(start).max(0) as usize,
                        &mut None,
                    )
                })
            })
            .flatten();
        value
            .and_then(|v| env.new_string(v).ok())
            .map_or(std::ptr::null_mut(), JString::into_raw)
    })
}
#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeEdit(
    mut env: JNIEnv<'_>,
    _: JObject<'_>,
    op: jint,
    start: jint,
    end: jint,
    value: JString<'_>,
) -> jboolean {
    guarded(0, || {
        let text = if value.is_null() {
            String::new()
        } else {
            match env.get_string(&value) {
                Ok(value) => String::from(value),
                Err(_) => return 0,
            }
        };
        let range = (start >= 0 && end >= start).then_some(start as usize..end as usize);
        u8::from(
            window()
                .and_then(|w| {
                    w.with_input(|h| {
                        match op {
                            0 => h.replace_text_in_range(range, &text),
                            1 => {
                                let n = text.encode_utf16().count();
                                h.replace_and_mark_text_in_range(range, &text, Some(n..n));
                            }
                            2 => h.unmark_text(),
                            _ => return false,
                        }
                        true
                    })
                })
                .unwrap_or(false),
        )
    })
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeExport(
    mut env: JNIEnv<'_>, _: JObject<'_>, name: JString<'_>, error: JString<'_>,
) {
    guarded((), || {
        if let Some(platform) = platform() {
            let outcome = (|| -> anyhow::Result<Option<String>> {
                if !error.is_null() {
                    anyhow::bail!("{}", String::from(env.get_string(&error)?));
                }
                if name.is_null() { return Ok(None); }
                Ok(Some(String::from(env.get_string(&name)?)))
            })();
            platform.document_exported(outcome);
        }
    });
}

#[unsafe(no_mangle)]
extern "system" fn Java_org_bmcbl_android_GpuiActivity_nativeAppearance(
    _: JNIEnv<'_>, _: JObject<'_>, dark: jboolean,
) {
    guarded((), || {
        if let Some(platform) = platform() {
            platform.set_system_dark_mode(dark != 0);
        }
    });
}
