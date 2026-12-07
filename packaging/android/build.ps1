param(
    [string]$Sdk = $env:ANDROID_HOME,
    [string]$Ndk = $env:ANDROID_NDK_HOME,
    [string]$Jdk = $env:JAVA_HOME,
    [ValidateSet('x86_64','arm64-v8a')][string]$Abi = 'x86_64',
    [string]$OutputDir = (Join-Path $PSScriptRoot '..\..\target\android-preview'),
    [string]$CargoTargetDir,
    [switch]$AppUi,
    [switch]$SmokePackage,
    [string]$KotlinStdlib,
    [string]$BuildTools = '35.0.0',
    [int]$CompileSdk = 36
)
$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$hostManifest = Join-Path $repoRoot 'crates/bmcbl-android-host/Cargo.toml'
Set-StrictMode -Version Latest
function Invoke-Checked($File, [string[]]$Arguments) {
    & $File @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$File exited with code $LASTEXITCODE" }
}
function Require-File($Path) {
    if (!(Test-Path -LiteralPath $Path -PathType Leaf)) { throw "Required file missing: $Path" }
    (Resolve-Path -LiteralPath $Path).Path
}
if ($SmokePackage -and !$AppUi) { throw "The isolated smoke package requires -AppUi." }
if (!$Sdk -or !$Ndk -or !$Jdk) { throw 'Supply -Sdk, -Ndk and -Jdk (JDK 17) or their environment variables.' }
$target = if ($Abi -eq 'x86_64') { 'x86_64-linux-android' } else { 'aarch64-linux-android' }
$clang = Require-File (Join-Path $Ndk 'toolchains/llvm/prebuilt/windows-x86_64/bin/clang.exe')
$androidJar = Require-File (Join-Path $Sdk "platforms/android-$CompileSdk/android.jar")
$buildToolsDir = Join-Path $Sdk "build-tools/$BuildTools"
$aapt = Require-File (Join-Path $buildToolsDir 'aapt2.exe')
$d8 = Require-File (Join-Path $buildToolsDir 'lib/d8.jar')
$align = Require-File (Join-Path $buildToolsDir 'zipalign.exe')
$signer = Require-File (Join-Path $buildToolsDir 'lib/apksigner.jar')
$java = Require-File (Join-Path $Jdk 'bin/java.exe')
$javac = Require-File (Join-Path $Jdk 'bin/javac.exe')
$keytool = Require-File (Join-Path $Jdk 'bin/keytool.exe')
$OutputDir = [IO.Path]::GetFullPath($OutputDir)
$null = New-Item -ItemType Directory -Force -Path $OutputDir
$stage = Join-Path $OutputDir (Join-Path $Abi ([Guid]::NewGuid().ToString('N')))
$classes = Join-Path $stage 'classes'; $dex = Join-Path $stage 'dex'
$null = New-Item -ItemType Directory -Force -Path $classes, $dex
$rustTargetDir = if ($CargoTargetDir) { [IO.Path]::GetFullPath($CargoTargetDir) } else { Join-Path $OutputDir 'cargo' }
$linkerVar = 'CARGO_TARGET_' + $target.ToUpperInvariant().Replace('-', '_') + '_LINKER'
$flagsVar = 'CARGO_TARGET_' + $target.ToUpperInvariant().Replace('-', '_') + '_RUSTFLAGS'
$oldLinker = [Environment]::GetEnvironmentVariable($linkerVar)
$oldFlags = [Environment]::GetEnvironmentVariable($flagsVar)
# Native transitive dependencies must use the NDK rather than host MSVC.
$nativeSuffix = $target.Replace('-', '_')
$llvmBin = Split-Path -Parent $clang
$nativeEnv = @{
    "CC_$nativeSuffix" = $clang
    "CXX_$nativeSuffix" = (Require-File (Join-Path $llvmBin 'clang++.exe'))
    "AR_$nativeSuffix" = (Require-File (Join-Path $llvmBin 'llvm-ar.exe'))
    "CFLAGS_$nativeSuffix" = "--target=${target}26"
    "CXXFLAGS_$nativeSuffix" = "--target=${target}26"
}
$oldNativeEnv = @{}

Push-Location $repoRoot
try {
    foreach ($name in $nativeEnv.Keys) {
        $oldNativeEnv[$name] = [Environment]::GetEnvironmentVariable($name)
        [Environment]::SetEnvironmentVariable($name, $nativeEnv[$name])
    }
    [Environment]::SetEnvironmentVariable($linkerVar, $clang)
    [Environment]::SetEnvironmentVariable($flagsVar, "-C link-arg=--target=${target}26 -C link-arg=-Wl,-z,max-page-size=16384")
    $profile = if ($AppUi) { 'android-ui' } else { 'android-preview' }
    $cargoArgs = @('build','--locked','--manifest-path',$hostManifest,
        '--target',$target,'--target-dir',$rustTargetDir,'--profile',$profile)
    if ($AppUi) { $cargoArgs += @('--features','app-ui') }
    Invoke-Checked 'cargo' $cargoArgs
    $native = Require-File (Join-Path $rustTargetDir "$target/$profile/libbmcbl_android_preview.so")
    $unsigned = Join-Path $stage 'unsigned.apk'
    $aligned = Join-Path $stage 'aligned.apk'
    $prefix = if ($SmokePackage) { "BMCBL-android-ui-smoke" } elseif ($AppUi) { "BMCBL-android-ui" } else { "BMCBL-android-preview" }
    $apk = Join-Path $OutputDir "$prefix-$Abi.apk"
    $manifest = Join-Path $PSScriptRoot 'AndroidManifest.xml'
    $hostFixture = '-'
    if ($SmokePackage) {
        $hostFixture = Join-Path $stage 'libbmcbl_host_fixture.so'
        Invoke-Checked $clang @("--target=${target}26",'-std=c11','-O2','-Wall','-Wextra','-Werror','-shared',
            '-Wl,-z,max-page-size=16384',(Join-Path $PSScriptRoot 'smoke/host_fixture.c'),'-landroid','-o',$hostFixture)
        [xml]$smokeManifest = Get-Content -LiteralPath $manifest -Raw
        $androidNs = "http://schemas.android.com/apk/res/android"
        $smokeManifest.manifest.SetAttribute("package", "org.bmcbl.android.smoke")
        $app = $smokeManifest.manifest.application
        $app.SetAttribute("debuggable", $androidNs, "true") | Out-Null
        $app.SetAttribute("label", $androidNs, "BMCBL UI Smoke") | Out-Null
        foreach ($activity in $app.activity) {
            $name = $activity.GetAttribute("name", $androidNs)
            if ($name.StartsWith(".")) {
                $activity.SetAttribute("name", $androidNs, "org.bmcbl.android$name") | Out-Null
            }
        }
        $hostActivity = $smokeManifest.CreateElement('activity')
        $hostActivity.SetAttribute('name', $androidNs, 'org.bmcbl.android.GameHostActivity') | Out-Null
        $hostActivity.SetAttribute('exported', $androidNs, 'false') | Out-Null
        $hostActivity.SetAttribute('process', $androidNs, ':game_host') | Out-Null
        $hostActivity.SetAttribute('screenOrientation', $androidNs, 'sensorLandscape') | Out-Null
        $null = $app.AppendChild($hostActivity)
        $manifest = Join-Path $stage 'AndroidManifest.xml'
        $smokeManifest.Save($manifest)
    }
    # Use the same logo as the desktop UI without committing a second bitmap.
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'res') -Destination $stage -Recurse
    $resources = Join-Path $stage 'res'
    $logoResources = Join-Path $resources 'drawable-nodpi'
    $null = New-Item -ItemType Directory -Force -Path $logoResources
    $logo = Require-File (Join-Path $repoRoot 'assets/icons/logo.png')
    Copy-Item -LiteralPath $logo -Destination (Join-Path $logoResources 'bmcbl_logo.png')
    $compiledResources = Join-Path $stage 'resources.zip'
    Invoke-Checked $aapt @('compile','--dir',$resources,'-o',$compiledResources)
    Invoke-Checked $aapt @('link','-o',$unsigned,'-I',$androidJar,'--manifest',$manifest,$compiledResources)
    $sources = @(Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot 'src') -Filter '*.java' -File -Recurse |
        ForEach-Object FullName)
    if ($SmokePackage) {
        $sources += @(Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot 'smoke') -Filter '*.java' -File -Recurse |
            ForEach-Object FullName)
    }
    Invoke-Checked $javac (@('--release','8','-encoding','UTF-8','-cp',$androidJar,'-d',$classes) + $sources)
    $compiled = @(Get-ChildItem -LiteralPath $classes -Filter '*.class' -File -Recurse | ForEach-Object FullName)
    if ($AppUi) {
        $gradleHome = if ($env:GRADLE_USER_HOME) { $env:GRADLE_USER_HOME } else { Join-Path $env:USERPROFILE '.gradle' }
        if (!$KotlinStdlib) {
            $cache = Join-Path $gradleHome 'caches/modules-2/files-2.1/org.jetbrains.kotlin/kotlin-stdlib/2.1.20'
            $jar = Get-ChildItem -LiteralPath $cache -Recurse -Filter 'kotlin-stdlib-2.1.20.jar' -File -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($jar) { $KotlinStdlib = $jar.FullName }
        }
        if (!$KotlinStdlib) { throw 'Pass -KotlinStdlib pointing to the official kotlin-stdlib 2.1.20 JAR.' }
        $metadataText = & cargo metadata --format-version 1 --locked --offline --manifest-path $hostManifest --filter-platform $target --features app-ui
        if ($LASTEXITCODE -ne 0) { throw 'Cannot locate the locked Android TLS verifier.' }
        $packages = ($metadataText | ConvertFrom-Json).packages
        $verifier = $packages | Where-Object name -eq 'rustls-platform-verifier-android'
        if (@($verifier).Count -ne 1) { throw 'Expected a single Android TLS verifier version.' }
        $verifierRoot = Split-Path -Parent $verifier.manifest_path
        $verifierAar = Require-File (Join-Path $verifierRoot "maven/rustls/rustls-platform-verifier/$($verifier.version)/rustls-platform-verifier-$($verifier.version).aar")
        $tlsJar = Join-Path $stage 'rustls-platform-verifier.jar'
        Invoke-Checked 'python' @('-c','import pathlib, sys, zipfile; pathlib.Path(sys.argv[2]).write_bytes(zipfile.ZipFile(sys.argv[1]).read("classes.jar"))',$verifierAar,$tlsJar)
        $compiled += @($tlsJar,(Require-File $KotlinStdlib))
    }
    Invoke-Checked $java (@('-cp',$d8,'com.android.tools.r8.D8','--min-api','26','--lib',$androidJar,'--output',$dex) + $compiled)
    $readelf = Require-File (Join-Path $llvmBin 'llvm-readelf.exe')
    $dynamic = & $readelf -d $native
    if ($LASTEXITCODE -ne 0) { throw 'Cannot inspect native APK dependencies.' }
    $cxx = '-'
    if ($dynamic -match 'Shared library: \[libc\+\+_shared\.so\]') {
        $cxx = Require-File (Join-Path $llvmBin "../sysroot/usr/lib/$target/libc++_shared.so")
    }
    $zip = 'import pathlib,sys,zipfile; z=zipfile.ZipFile(sys.argv[1],"a"); [z.write(p,p.name) for p in sorted(pathlib.Path(sys.argv[2]).glob("classes*.dex"))]; root="lib/"+sys.argv[4]+"/"; z.write(sys.argv[3],root+"libbmcbl_android_preview.so",compress_type=zipfile.ZIP_DEFLATED,compresslevel=3); z.write(sys.argv[5],root+"libc++_shared.so") if sys.argv[5]!="-" else None; z.write(sys.argv[6],root+"libbmcbl_host_fixture.so") if sys.argv[6]!="-" else None; z.close()'
    Invoke-Checked 'python' @('-c',$zip,$unsigned,$dex,$native,$Abi,$cxx,$hostFixture)
    Invoke-Checked $align @('-P','16','-f','4',$unsigned,$aligned)
    $key = Join-Path $OutputDir 'debug.keystore'
    if (!(Test-Path -LiteralPath $key)) {
        Invoke-Checked $keytool @('-genkeypair','-keystore',$key,'-storepass','android','-keypass','android',
            '-alias','androiddebugkey','-keyalg','RSA','-keysize','2048','-validity','10000','-dname','CN=BMCBL Android Debug')
    }
    Invoke-Checked $java @('-jar',$signer,'sign','--ks',$key,'--ks-pass','pass:android',
        '--key-pass','pass:android','--out',$apk,$aligned)
    Invoke-Checked $java @('-jar',$signer,'verify','--verbose',$apk)
    Get-Item -LiteralPath $apk
} finally {
    Pop-Location
    [Environment]::SetEnvironmentVariable($linkerVar, $oldLinker)
    [Environment]::SetEnvironmentVariable($flagsVar, $oldFlags)
    foreach ($name in $oldNativeEnv.Keys) {
        [Environment]::SetEnvironmentVariable($name, $oldNativeEnv[$name])
    }
}
