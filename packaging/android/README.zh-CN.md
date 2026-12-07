# BMCBL Android 渲染预览

APK 宿主和打包文件位于 `packaging/android`。Rust JNI 由根 Cargo 工作区成员 `bmcbl-android-host` 管理，使用根目录锁文件，不复制桌面启动器。

这是 Android 图形移植的预览 APK，不是桌面启动器移植成品。两枚按钮会替换同一个 Android Surface，在独立 GPU Owner 线程分别运行：

- **OpenGL ES**：Nova-GFX 的 Android EGL Surface 和 ES 3 着色器，不复用桌面 OpenGL 4.5 Device。
- **Vulkan**：Nova-GFX Vulkan Device、ANativeWindow 交换链以及编译成 SPIR-V 的 WGSL 三角形。驱动必须满足 Nova-GFX 检查的能力，包括 Android 上的 Vulkan 1.3。

切换失败会在界面和日志里注明，不会偷偷回退到另一个 API。渲染预览工具条由 Android 控件绘制；点击 **Open GPUI Window (Vulkan)** 则打开由 `gpui_android` 驱动、实际由 GPUI 绘制的单窗口，带触控计数和 Android 输入法文本框。OpenGL ES 三角形仍是独立探针，不是 GPUI 渲染后端。此 APK 不是 BMCBL 首页或游戏启动器。

## 编译与验证（Windows）

安装 Android SDK platform 36、build-tools 35.0.0、Android NDK、JDK 17 和 Python 3，再安装仓库 Rust 工具链所需的编译目标：

```powershell
rustup target add x86_64-linux-android
./packaging/android/build.ps1 -Sdk $env:ANDROID_HOME -Ndk $env:ANDROID_NDK_HOME -Jdk $env:JAVA_HOME
./packaging/android/verify.ps1 -Adb 'path/to/adb.exe' -Serial '127.0.0.1:16416'
```

ARM64 改用 `rustup target add aarch64-linux-android` 和 `-Abi arm64-v8a`。默认产物写到 `target/android-preview`，可用 `-OutputDir` 改盘。覆盖安装时须保留同一输出目录的调试签名。验证脚本只安装 `org.bmcbl.android`，在指定序列号上分别启动两个后端，把截图及筛选后的日志写到 APK 旁。判断时应查看截图中有无渲染出的彩色三角形，而不只看工具栏或日志。

GPUI 预览通过 Android 存储访问框架单选、多选及保存测试文件。导入复制到应用私有目录，不改原文件；保存直接写入用户选定的文档。不支持将系统选择的目录当成本地路径。使用 `--ez ime_smoke true` 启动 `.GpuiActivity` 后点击文本框，可运行组合文字、中文提交和 emoji 按码点删除的输入法桥接测试。

## 构建 BMCBL 主界面

APK 打包时复用桌面的 `assets/icons/logo.png` 作为 Android 启动器图标
前景，普通包和独立 smoke 包都使用同一套自适应图标资源。

传入 -AppUi 生成 BMCBL-android-ui-<abi>.apk，启动真实 GPUI 首页、导航、
设置和首次引导。Activity extra tools_preview=true 可打开旧的探针。UI 包
使用锁定 Rust 依赖中的 Android TLS 校验器 AAR，以及官方 Kotlin stdlib
2.1.20 JAR（本地 Gradle 无缓存时，用 -KotlinStdlib 指定文件）。配置位于
应用私有目录，账户记录通过 Android Keystore 加密。

使用 -AppUi -SmokePackage 可生成独立可调试应用 org.bmcbl.android.smoke，
用于验证首次启动和已有配置，不修改常用包的数据。不要分发 smoke 包。

启动器默认随传感器横屏。Android 11 及以上采用全屏布局，不额外为
挖孔和系统手势区留白；系统栏或键盘实际显示时仍应用系统给出的内边距。
边缘滑动可临时唤出系统栏。窄窗口一次只显示一页：点版本进入详情，
用返回键回到列表；宽窗口继续复用桌面的双栏布局。

安装包声明 Android 游戏类别，供支持的系统识别。实际游戏模式由系统或
用户选择；启动器不会强制开启性能模式，也不会修改 Minecraft 的设置。

USB 真机验收时，用 `adb devices -l` 确认设备序列号，再直接安装独立的 ARM64
测试包：

```powershell
adb -s <序列号> install --no-incremental -r <ARM64测试包路径>
```

如手机弹出 USB 授权或安装确认，请在手机上完成。启动器不会关闭系统的安装保护。

UI 包与桌面 workspace 使用相同的开发编译设置：`opt-level=3`、
`debug="line-tables-only"`，panic 时展开栈。

GPUI 主窗口默认 Vulkan。要让同一个 GPUI 窗口和场景渲染器走实验性
GLES 3.2，先停止 smoke 包，再带 extra 启动：

```powershell
adb -s 127.0.0.1:16416 shell am force-stop org.bmcbl.android.smoke
adb -s 127.0.0.1:16416 shell am start -n org.bmcbl.android.smoke/org.bmcbl.android.GpuiActivity --ez gpui_gles true
```

在 `BMCBLAndroid` 日志确认后端和首次呈现。它不走独立三角形探针，
初始化失败也不会悄悄切回 Vulkan。下次冷启动省略 extra 即恢复 Vulkan。

管理页通过系统文件选择器导入 APK/APKS。APKS 按有界大小逐个检查 ZIP
条目的长度与 CRC，并由 Android 包解析器核对基础包和分包的包名、版本及结构。
通过包结构检查后可归档到应用私有目录。第三方签名、无签名或无法验证签名的包会持续显示警告，不登记可运行 ABI。
实例按 UUID 区分，重启仍保留；不修改所选原文件或系统 Minecraft。
这不是所有分包的独立密码学验签，不安装系统应用、不检查 Play 购买资格，
也不运行隔离实例。

版本身份取自 Android 解析的清单。正式版/预览版先以 versionCode 和
versionName 匹配离线[版本记录](https://github.com/minecraft-linux/mcpelauncher-versiondb/tree/36c1a3727b62dce4721a0c646753b1088db5a792)，也识别清单版本名明确携带的预览标记。
不匹配的纯数字版本显示「渠道待确认」，仍可归档；不按文件名、签名或原生库猜测渠道。
归档不改变对已安装游戏的启动检查，也不会运行归档包。

隔离版本的地图页可在应用内编辑已导入世界的 level.dat，复用可视化设置和
带类型的 NBT JSON 编辑器。保存时私下保留上一版 level.dat，不改区块。
桌面端的 2D／3D 方块编辑和系统版游戏私有存档编辑暂不支持。
隔离版本的地图页支持手动选择 .mcworld 或 .zip 备份（可含一层
外部文件夹）。系统版游戏的私有存档是另一条链路：启动器不直接读取，
系统版地图页会解释限制并提供 Minecraft 官方备份说明，不显示成空列表。

Xbox 菜单可切换 BMCBL 已保存的账号，不改变系统 Minecraft 或
Google Play 里的账号。若选中的 BMCBL 账号无法交接给系统版，
系统启动入口会拒绝启动，避免误用游戏里原来的账号。

Play 游戏进度入口会在可用时打开 Google Play 游戏。玩家资料选择和
受支持的同步由 Google 和游戏负责，启动器不读取 Google 凭证或存档。
未安装服务时仍可打开官方说明。
## 动画测试

Android 在启动、恢复及设置变化时读取系统动画设置。动画时长缩放为零
时保留减弱动效，非零时使用 BMCBL 自己的正常动效参数。帧节奏只能说明
缓冲区何时呈现；要确认动画确实播放，应单独录屏核对中间位置和最终状态，
尤其是快速切换页面后的收尾。

让独立 smoke 包停在首页，用对应 ADB 路径、序列号和输出目录运行
measure-animation.ps1。默认坐标针对 MuMu 的 1600×900 布局；其他尺寸
请传 HomeX、TasksX 和 NavY。加 -SettingsScroll 可同时测设置页触控
滚动；可用 SettingsTabX 和 SettingsTabY 固定设置子页。A/B 对照时应
保持设备、窗口尺寸、编译档位、后端（除非正在比较后端）和测试数据一致。
脚本先预热，再反复切换首页和任务页，
采集实际 GPUI SurfaceView 的 SurfaceFlinger BLAST 层呈现时间；这不是
Java View 帧时间、GPU 执行时间或点按到显示延迟。重复时间戳和未呈现帧
不记入间隔；原始 CSV 按轮保留。录屏应另外运行，避免编码影响帧节奏。
比较后端时两边都用真实 GPUI 界面，不拿独立 GLES 三角形探针作对照。

要测双指滚动，用 JDK 17 和 SDK platform 36 编译
`perf/BmcblTouchBench.java`，用 D8（`--min-api 26`）生成
`classes.dex` 并推送到测试模拟器的 `/data/local/tmp/bmcbl-touch-benchmark.dex`，
再给脚本加 `-TwoFingerScroll`。Android 15 测试程序会单独记录同步输入派发耗时，
不把它当作触控到屏幕显示的延迟。

## 游戏与模组边界

Android「下载」页的「游戏」与 CurseForge 分开。购买和系统安装由
Google Play 处理。可选择本地包导入，也可以归档手机当前已安装、签名
受信任的 Minecraft 基础包和分包，无需再次下载。归档只包含安装包，
不读取系统版的账号凭证或地图，也不代表能在 BMCBL 内启动游戏。
BMCBL 的 Microsoft/Xbox 登录不能提供 Google Play 的购买授权。

Android 实例通过 UUID 隔离世界、资源包、行为包与 Mod 路径，放在应用
私有目录，按设备 ABI 优先顺序匹配包内 ABI。Android 与桌面共用版本行、
标题栏、标签栏和内容工具栏；Android 改名只改显示名，不搬动文件。
选中启动器管理的实例后，
「模组」标签可按实例导入、导出原生 .so，显示 ELF 架构，但不装载、执行或验证游戏运行兼容性。
可在地图和资源包标签页查看内容，通过系统文件选择器导入、导出
`.mcworld` 和 `.mcpack`。资源和行为包按清单分类，同实例重复 UUID
不覆盖。包名优先使用当前语言的 texts 翻译，缺失时再回退英文和清单名称。
不会访问其他应用的目录，也不会在运行中的游戏内启用内容。
APK 分包规则在独立验证器提供元数据后，检查包名、签名者集合、版本
和兼容 ABI；不自行验证 APK 签名、购买授权或启动结果。首页打开
已安装的 Android 应用，旁边的下载键跳转 Google Play 官方页面。
BMCBL 的 Microsoft/Xbox 账号不等于游戏内登录或 Google Play 购买授权。
后续独立实例
应核验包身份，以系统文档授权导入，并在装有正版 Minecraft 的 ARM64 设备
验证游戏和原生模组，不复用桌面的 UWP、Proton 或 DLL 流程。参见已核对
的 [LeviLauncher Android 固定版本](https://github.com/LiteLDev/LeviLauncher-Android/blob/b9999ae57a8383eea15ce0279d0e832b10c7c424/README.md#L30-L51)。

导入实例的「统计」页提供「检查内启动所需文件」。它检查主包和分包结构，查找与 BMCBL 进程架构匹配的引擎，并统计含资源的分包。此操作不验证购买授权、不执行 APK，也不会将实例标成可启动。


## 游戏宿主冒烟测试

仅独立的 `-AppUi -SmokePackage` 构建包含私有宿主与随包编译的 NDK 测试渲染器。
在测试设备运行：

```powershell
adb -s SERIAL shell am start -W -n org.bmcbl.android.smoke/org.bmcbl.android.GpuiActivity --ez game_host_smoke true
```

应看到原生绿色棋盘格，点触后变色，按系统返回或界面返回键回到 GPUI。
Logcat 的 `BmcblGameHost` 标签记录两个进程的 PID、原生缓冲区提交和返回状态；
提交不等于显示，需核对实屏。测试不运行 Minecraft、导入包内代码或模组，
不改动游戏数据，不作为正式启动入口。
