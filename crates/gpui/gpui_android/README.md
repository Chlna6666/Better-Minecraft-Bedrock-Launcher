# gpui_android

Android single-window GPUI platform. The Activity owns its UI Looper and Surface;
the crate owns the GPUI window connection, layout scale, display scheduling, input
dispatch, font selection and Nova rendering (Vulkan by default; GLES 3.2 is
experimental). The Android APK supplies JNI,
Choreographer callbacks and the Java InputConnection. Gfx does not depend on Android
application code.

Host startup must bind an Activity through `install_platform` on its own UI thread
before calling `gpui_platform::application()`. Retain the Application and platform
through the Activity lifetime. Stop drawing and retire the GPU surface before
returning from Android's surface destruction callback. Android logical sizes are in
density-independent pixels; swapchain extents always use native physical pixels.
Before the first window is published, an initialization failure tries the other
compiled backend once. Hosts can select `RendererFallback::Disabled` with
`set_initial_renderer_fallback` before opening the window for strict testing.
Read `AndroidWindow::renderer_backend` after creation to see the backend in use;
surface recreation never changes it.

The host uses Android's Storage Access Framework for document selection and export.
App::prompt_for_files supports single or multiple files and extension hints. The host
returns bounded, app-private copies, never paths synthesized from content: URIs.
App::export_document streams a completed local file to the selected document;
its result is a display name, not a filesystem path. Directory capability is not
implemented by the local-path API.

Validate the platform crate without an APK host:

```sh
cargo check --locked -p gpui_android --target aarch64-linux-android
cargo check --locked -p gpui_android --target x86_64-linux-android
```

An Android NDK and matching Rust targets are required. The host and APK
packaging are outside this crate. Android multi-window integration, directory
selection, credential storage and rich accessibility are not provided by this
adapter.
