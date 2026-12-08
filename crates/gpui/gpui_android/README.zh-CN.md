# gpui_android

GPUI 的 Android 单窗口平台。Activity 拥有 UI Looper 和 Surface；本 crate
负责 GPUI 窗口、布局缩放、帧调度、输入分发、字体和 Nova 渲染
（默认 Vulkan，可实验性使用 GLES 3.2）。
APK 负责 JNI、Choreographer 回调与 Java InputConnection。gfx 不依赖 Android 应用代码。

宿主在 Activity 的 UI 线程调用 `install_platform` 后再调用
`gpui_platform::application()`，并持有 Application 和平台直到 Activity 销毁。
Surface 销毁回调返回前应停止呈现并释放 GPU Surface。布局和触控用逻辑像素，
交换链用 Surface 的物理像素。
首个窗口发布前，初始化失败会尝试另一个已编译后端一次。做严格后端测试时，
宿主可在打开窗口前用 `set_initial_renderer_fallback` 设为 `RendererFallback::Disabled`。
窗口创建后通过 `AndroidWindow::renderer_backend` 获取实际后端；重建 Surface 不会切换。

选文件和另存使用 Android 系统的存储访问框架（SAF）。App::prompt_for_files
支持单选、多选和扩展名提示，返回有大小限制的应用私有副本，不把 content: URI
转换成伪路径。App::export_document 将已生成的文件流式写入用户选中的文档，
返回显示名称而非文件系统路径。现有路径接口不支持选择 Android 目录。

可独立检查平台 crate，无需构建 APK：

```sh
cargo check --locked -p gpui_android --target aarch64-linux-android
cargo check --locked -p gpui_android --target x86_64-linux-android
```

需要 Android NDK 和对应的 Rust 目标。宿主和 APK 打包不属于此 crate。
此实现不包含 Android 多窗口、目录选择、系统凭据或完整无障碍。
