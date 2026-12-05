# egpui

[English](README.md)

`egpui` 是建立在独立维护的 `gpui` GUI 核心之上的桌面应用层。

它提供：

- `ApplicationHost` 生命周期、headless 模式、服务注册与基于 deadline 的关闭；
- 应用持有的 Tokio/Rayon 运行时（`RuntimeProvider`）；
- `TaskScope` 结构化取消与显式 `TaskOutcome` 终态；
- 有界 `UiHandle`、`UiStreamBridge<T>` 与合并快照通道，把后台结果送回 GPUI 前台；
- `UiTaskBridge`：高频进度合并 + 一次无损终态更新；
- Fluent i18n 目录、BCP 47 fallback、复数、RTL 元数据与 locale 快照；
- 通用持久任务记录与原子 checkpoint；
- `DurableWorkflowCoordinator`：handler 注册、重启恢复与终态持久化。

## 边界

- 不包含 BMCBL 路由、下载/归档语义或任务管理策略；这些留在应用中。
- i18n 层与业务无关：消息 key、目录文件与文案由应用持有。
- GPUI 前台工作仍使用 GPUI 的 `App`/`AsyncApp` 执行域；`egpui` 不要求调用方构造或检测
  Tokio runtime。
- 下载、解压等大任务通过 `TaskScope` 调度，`UiTaskBridge` 只传进度/终态，不执行 IO。

## 构建与测试

```powershell
cargo check -p egpui
cargo test -p egpui
```

## 文档

- [架构](../../docs/ARCHITECTURE.md)
- [crate 目录](../../docs/CRATES.md)
- [English README](README.md)

## 系统服务

启用 `desktop` feature。关闭默认 feature 可单独使用系统服务和 Fluent，
不链接第二份 GPUI；默认 `gpui-integration` 仍提供原有的 host 和适配器。

- `desktop::instance`：在应用拥有的用户目录中持有 OS 锁；重复启动只唤醒，不传参。
- `desktop::tray`：UI 线程管理托盘，有界异步通道接收菜单事件。Linux 需要托盘宿主
  （如 Plasma 或 GNOME 对应扩展），不依赖 GTK。Windows 的托盘锚点负责按显示器
  工作区、边缘及 DPI 放置应用自己的弹窗，应用负责 UI。原生菜单默认保留，Windows 调用方也可选择自行处理右键菜单。
- `desktop::taskbar`（Windows）：绑定调用方的原生主窗口，提供 Explorer 缩略图图片与按钮，
  通过有界通道传出命令。桥接层可刷新已打开的预览，并提供 Shell 深浅色及高对比度信号；不绘制或替换 Explorer 的预览容器。
- `desktop::notification`：Linux 需要系统通知服务、macOS 需要应用包和系统授权，
  Windows Toast 需要已登记的 AUMID。便携 Windows 应用可使用固定 GUID 的托盘发通知。
- `I18nService::use_system_locale` 匹配系统语言偏好，不支持时回退至应用源语言。
  业务文案和产品策略均归应用。

```powershell
cargo test --locked -p egpui --no-default-features --features desktop
```
