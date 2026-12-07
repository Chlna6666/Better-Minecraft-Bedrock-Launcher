# BMCBL Android renderer preview

The Android APK shell lives in `packaging/android`. Its Rust JNI host is the `bmcbl-android-host` member of the root Cargo workspace and uses the root lockfile. Android builds do not require separate copies of the desktop launchers.

This is an Android bring-up APK, not the desktop launcher port. The two buttons replace the same Android Surface and run separate native rendering paths on a dedicated owner thread:

- **OpenGL ES**: Nova-GFX Android EGL surface and an ES 3 shader, separate from the desktop OpenGL 4.5 device.
- **Vulkan**: Nova-GFX Vulkan device, ANativeWindow swapchain and a WGSL triangle compiled to SPIR-V. Requires the capabilities checked by Nova-GFX, including Vulkan 1.3 on Android.

Switching is explicit: a backend error is shown and logged, never silently replaced by the other API. The renderer preview toolbar is Android-native. **Open GPUI Window (Vulkan)** opens a separate single-window Activity drawn by GPUI through `gpui_android`, with a touch counter and an Android IME field. GPUI does not use the OpenGL ES triangle renderer. The BMCBL home page and game launch are not part of this APK.

## Build and verify (Windows)

Install the Android SDK platform 36 and build-tools 35.0.0, Android NDK, JDK 17, and Python 3. The repository toolchain needs the Rust Android standard library:

```powershell
rustup target add x86_64-linux-android
./packaging/android/build.ps1 -Sdk $env:ANDROID_HOME -Ndk $env:ANDROID_NDK_HOME -Jdk $env:JAVA_HOME
./packaging/android/verify.ps1 -Adb 'path/to/adb.exe' -Serial '127.0.0.1:16416'
```

For ARM64 use `rustup target add aarch64-linux-android` and build with `-Abi arm64-v8a`. The default output is `target/android-preview`; pass `-OutputDir` to build on another drive. The debug signing key is specific to the output directory; keep it when installing an update over an existing preview. Verification installs only `org.bmcbl.android`, explicitly starts each backend on the chosen serial, and stores screenshots and filtered logs next to the APK. Check the screenshots for a colored triangle, not just the toolbar or log.

The GPUI preview includes Android’s Storage Access Framework for single and multiple file selection and saving a test document. Selected input documents are copied into private app storage without modifying their source. Export writes to the chosen document. Selecting a folder as a local filesystem path is not supported. To exercise the preview's IME bridge, launch `.GpuiActivity` with `--ez ime_smoke true` and tap the text field; the probe replaces a composition with CJK text and deletes an emoji by code point.

## BMCBL UI build

APK packaging uses the desktop `assets/icons/logo.png` as the Android launcher
icon foreground. Both the standard package and the isolated smoke package use
the adaptive icon resources.

Pass -AppUi to build BMCBL-android-ui-<abi>.apk with the actual GPUI home,
navigation, settings, and first-run screens. The launcher opens that UI;
the old rendering and input probes remain available with the Activity extra
tools_preview=true. The UI build adds the Android TLS verifier AAR from the
locked Rust dependency and requires the official Kotlin stdlib 2.1.20 JAR
(-KotlinStdlib if it is not in the local Gradle cache). It uses the app
sandbox for settings and Android Keystore for account records.

To exercise first-run states without modifying production package data,
use -AppUi -SmokePackage. It produces the separate debuggable app ID
org.bmcbl.android.smoke. Do not distribute the smoke build.

The launcher opens in sensor-controlled landscape by default. On Android 11+
the launcher uses the full display without reserving cutout or system-gesture
padding. Visible system bars and the keyboard still supply their own insets.
Swipe from an edge to reveal system bars. Narrow
windows use one pane at a time: select a version to open its details, and
use Back to return to the list. Wide windows still use the shared two-pane layout.

The Android package declares the game app category so compatible devices
can recognize it. The active Game Mode remains a system or user choice;
this does not force Performance mode or change the Minecraft app's settings.

For a USB-connected test phone, select the exact serial from `adb devices -l`
and install the isolated ARM64 APK directly:

```powershell
adb -s <serial> install --no-incremental -r <path-to-smoke-arm64-apk>
```

Confirm any USB authorization or installation prompt on the phone. If the
device blocks installation, the launcher does not disable OS protections.

The UI build uses the same development optimization and symbol policy as
the desktop workspace: `opt-level=3`, `debug="line-tables-only"`, and unwind.

The GPUI window defaults to Vulkan. To request the experimental GLES 3.2
backend through the same GPUI window and scene renderer, force-stop the smoke
app and then start its Activity with the following extra:

```powershell
adb -s 127.0.0.1:16416 shell am force-stop org.bmcbl.android.smoke
adb -s 127.0.0.1:16416 shell am start -n org.bmcbl.android.smoke/org.bmcbl.android.GpuiActivity --ez gpui_gles true
```

Check the `BMCBLAndroid` log for the renderer and first present; the extra does
not select the separate triangle test or silently switch to Vulkan on failure.
Remove the extra on the next cold launch to use Vulkan.

The Manage page uses the system file picker to import APK/APKS files. APKS
inspection bounds the extracted size, checks each ZIP entry's length and CRC,
and gives the complete set to Android's package parser to check identity,
version and split structure. Third-party-signed and unsigned or unverifiable
packages can be archived with a persistent warning; no executable ABI is registered.
Instances are keyed by UUID and survive restart without changing the
source or the installed game. The archive remains inert: this does not
independently authenticate every split, install an Android app, verify Play
entitlement, or run an isolated instance.

Release and Preview labels come from the parsed manifest's exact
versionCode and versionName pair, matched to a pinned [version index](https://github.com/minecraft-linux/mcpelauncher-versiondb/tree/36c1a3727b62dce4721a0c646753b1088db5a792),
or an explicit preview marker in the manifest version. Unmatched numeric
versions can be archived as channel-unconfirmed; filenames and native
libraries do not determine the channel. This does not change launch checks
for the system-installed game.

The Maps tab offers an in-app level.dat editor for imported, launcher-owned
worlds. It reuses the visual settings and typed NBT JSON editor. Saving keeps the
previous level.dat privately and leaves chunk data alone. The desktop 2D/3D
block editor and editing the system game's private worlds are not available.
The Maps tab for an isolated version accepts an explicitly selected .mcworld
or .zip backup, including a world inside a single wrapper folder. Worlds in
the system-installed Minecraft are different: its private folders are not
read through the launcher, and Manage links to Minecraft's official Android
backup instructions instead of reporting an empty world list.

The Xbox menu switches between accounts saved by BMCBL; it does not change
the account inside system Minecraft or Google Play. The Android system launch
path blocks account-bound launches instead of opening Minecraft under an
unconfirmed Xbox identity.

The Play Games progress entry opens Google's Play Games app if available.
Profile selection and supported progress synchronization stay with Google
and the game; the launcher never reads Google credentials or saved games.
Official help remains available when the service is not installed.
## Animation benchmark

Android reads the system animator setting on start/resume and when the setting
changes. A zero scale keeps reduced motion; a nonzero value enables BMCBL's
normal motion presets. A frame cadence result alone does not prove an animation
ran. Capture a separate recording and verify intermediate geometry and the final
state, especially on a rapid route switch.

With the isolated smoke app open on the Home page, run
measure-animation.ps1 with its ADB path, serial and an output directory.
The default navigation coordinates are for the 1600×900 MuMu layout; override
HomeX, TasksX and NavY if needed. Pass -SettingsScroll to also measure touch
scrolling in a Settings tab; use SettingsTabX and SettingsTabY to select the
same tab across runs. For A/B comparisons use the same device, viewport, build
profile, backend (unless comparing backends), and test data. This measures timestamps of actually presented
buffers from the app's specific SurfaceFlinger BLAST layer, not Java View frame
times, GPU execution time, or tap-to-display latency. The harness alternates
warm Home/Tasks navigation after a warmup. It omits duplicate and non-presented
timestamps and emits raw per-burst CSVs. Record video separately to avoid
including encoder overhead in frame pacing. To compare rendering backends, use
the same GPUI smoke UI for both, never the standalone GLES triangle.

For a two-contact scroll test, compile `perf/BmcblTouchBench.java` with
JDK 17 against SDK platform 36, dex the class with D8 (`--min-api 26`), and
push the resulting `classes.dex` to `/data/local/tmp/bmcbl-touch-benchmark.dex`
on the test emulator. Run the script with `-TwoFingerScroll` on the same
foreground smoke app. The Android 15 test fixture reports synchronous input
dispatch times separately; they are not input-to-display latency.

## Game and mod boundaries

The Android Download page has a Game tab, separate from CurseForge. Google
Play handles purchases and system installs. BMCBL can import a user-selected
package set, or archive the base and splits of the installed, known-signed
Minecraft without fetching it again. The archive only includes package files,
not account credentials or the installed game's worlds. It is not an
in-launcher playable installation. A Microsoft/Xbox login in BMCBL does not
provide Google Play entitlement.

Android instance metadata and directories are application-private. Worlds,
resource packs, behavior packs and mod paths are isolated by instance UUID,
and compatible package ABIs are matched against the device's ordered ABI list.
Android and desktop share the version rows, header, tabs, and content controls.
Renaming an Android instance changes its display label without moving its files.
Pack names prefer the launcher locale, then English, then the manifest value.

The Mods tab archives user-selected native libraries (.so) per instance, shows
their ELF architecture, and exports the same bytes. They are not loaded or
enabled; the ELF check is not a runtime compatibility check.

The Maps and Resource Packs tabs list content from the selected launcher
instance. Use Android's document picker to import or export `.mcworld` and
`.mcpack` files. Pack manifests determine resource versus behavior routing;
duplicate pack UUIDs are not overwritten. These operations never access
another app's storage or activate content in a running game.
Package-set policy checks the package name, current signer set, base/split
versions and compatible ABI, after an independent verifier supplies the metadata;
it does not itself verify APK signatures or purchases. The home action opens
the installed Android app; its download button links to the official Google Play
listing. BMCBL Microsoft/Xbox accounts are independent of game login and Play
purchases. For a future isolated game runner, use verified package metadata,
document access for explicit imports, and a compatible ARM64 device with a
legitimate Minecraft installation. Do not use desktop UWP/Proton/DLL flows.
See [LeviLauncher Android at the reviewed revision](https://github.com/LiteLDev/LeviLauncher-Android/blob/b9999ae57a8383eea15ce0279d0e832b10c7c424/README.md#L30-L51).

In an imported instance’s Statistics tab, **Check in-app launch files** checks the base and split APK layout, finds the engine for BMCBL’s process ABI, and reports which parts carry assets. It does not verify purchase entitlement, execute an APK, or make the instance launchable.


## Game host smoke test

Only the separate `-AppUi -SmokePackage` build contains the private game host and
its bundled NDK test renderer. On a test device, run:

```powershell
adb -s SERIAL shell am start -W -n org.bmcbl.android.smoke/org.bmcbl.android.GpuiActivity --ez game_host_smoke true
```

The fixture must display a green native checkerboard, change color on a tap, and
return to GPUI through Back or the return button. Logcat tag `BmcblGameHost` logs
the launcher and host PIDs, native buffer submission, and the result returned to
GPUI. Submission alone is not proof of presentation; check the actual display.
The fixture doesn't load Minecraft, imported APK code, or mods, and doesn't
touch game data. This is not a supported game launch mode.
