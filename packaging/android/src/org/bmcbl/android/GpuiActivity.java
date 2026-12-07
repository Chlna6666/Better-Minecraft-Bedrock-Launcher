package org.bmcbl.android;

import android.animation.ValueAnimator;
import android.app.Activity;
import android.database.ContentObserver;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.text.InputType;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.util.Log;
import android.view.Choreographer;
import android.view.Display;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.ExtractedText;
import android.view.inputmethod.ExtractedTextRequest;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;
import java.util.concurrent.atomic.AtomicBoolean;

/** Activity host for the native GPUI single-window backend. */
public final class GpuiActivity extends Activity {
    static { System.loadLibrary("bmcbl_android_preview"); }

    private native boolean nativeSurface(Surface surface, int w, int h, float scale, String files, boolean toolsPreview, boolean dark, boolean gles);
    private native void nativeAppearance(boolean dark);
    private native void nativeContentInsets(float top, float right, float bottom, float left);
    private native void nativeAnimationPreference(boolean enabled);
    private native void nativeSystemLocales(String languageTags);
    private native void nativeWork();
    private native void nativeFrame();
    private native void nativeDetach();
    private native void nativeDestroy();
    private native void nativeFocus(boolean focused);
    private native void nativeVisibility(boolean visible);
    private native void nativeTouch(int id, int phase, float x, float y, float pressure);
    private native void nativeTouchMoves(float[] contacts, int count);
    private native boolean nativeHasInput();
    private native long nativeSelection();
    private native long nativeMarked();
    private native void nativeDocuments(String[] paths, String error);
    private native String nativeText(int start, int end);
    private native boolean nativeEdit(int operation, int start, int end, String value);
    private final Handler ui = new Handler(Looper.getMainLooper());
    private final AtomicBoolean workPending = new AtomicBoolean();
    private final AtomicBoolean framePending = new AtomicBoolean();
    private RenderView view;
    private boolean destroyed;
    private boolean openKeyboardAfterFrame;
    private boolean pendingImeSmoke;
    private static final int GAME_HOST_SMOKE = 0x424d;
    private boolean hostSmokeRunning;
    private final ContentObserver animationPreferenceObserver = new ContentObserver(ui) {
        @Override public void onChange(boolean selfChange) { updateAnimationPreference(); }
    };

    private void updateAnimationPreference() {
        if (destroyed) return;
        // Read the setting at the observer event; the framework's process animator scale may
        // receive its own update later. Use its public API as the fallback.
        final float fallback = ValueAnimator.areAnimatorsEnabled() ? 1f : 0f;
        final float scale = Settings.Global.getFloat(
            getContentResolver(), Settings.Global.ANIMATOR_DURATION_SCALE, fallback);
        nativeAnimationPreference(Float.isFinite(scale) ? scale > 0f : fallback > 0f);
    }

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        // Locale changes recreate this Activity (locale is not in configChanges).
        // Publish the new preference before the native UI chooses its first language.
        nativeSystemLocales(getResources().getConfiguration().getLocales().toLanguageTags());
        getContentResolver().registerContentObserver(
            Settings.Global.getUriFor(Settings.Global.ANIMATOR_DURATION_SCALE),
            false, animationPreferenceObserver);
        updateAnimationPreference();
        getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
        pendingImeSmoke = getIntent().getBooleanExtra("ime_smoke", false);
        view = new RenderView(this);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            final android.view.Window window = getWindow();
            window.setDecorFitsSystemWindows(false);
            final WindowManager.LayoutParams attributes = window.getAttributes();
            attributes.layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
            window.setAttributes(attributes);
            // Keep the GPU surface full size; only GPUI's interactive content is inset.
            view.setOnApplyWindowInsetsListener((surface, insets) -> {
                // BMCBL deliberately lays out edge-to-edge in immersive mode. Still
                // accommodate a visible keyboard or system bar; do not reserve extra
                // padding for cutouts or for the system's swipe recognition regions.
                final android.graphics.Insets safe =
                    insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.ime());
                final float density = getResources().getDisplayMetrics().density;
                nativeContentInsets(safe.top / density, safe.right / density,
                    safe.bottom / density, safe.left / density);
                return WindowInsets.CONSUMED;
            });
        }
        setContentView(view);
        view.requestFocus();
        view.requestApplyInsets();
        enterImmersiveMode();
        if (state == null) maybeOpenHostSmoke(getIntent());
    }

    @Override protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        maybeOpenHostSmoke(intent);
    }

    private void maybeOpenHostSmoke(Intent request) {
        if (!"org.bmcbl.android.smoke".equals(getPackageName())
            || (getApplicationInfo().flags & ApplicationInfo.FLAG_DEBUGGABLE) == 0
            || !request.getBooleanExtra("game_host_smoke", false)
            || hostSmokeRunning) return;
        // Explicit, same-package component. Never forward intent extras or a data URI.
        Intent host = new Intent().setClassName(getPackageName(), "org.bmcbl.android.GameHostActivity");
        try {
            startActivityForResult(host, GAME_HOST_SMOKE);
            hostSmokeRunning = true;
            Log.i("BmcblGameHost", "requested from GPUI pid=" + android.os.Process.myPid());
        } catch (android.content.ActivityNotFoundException unavailable) {
            Log.e("BmcblGameHost", "Smoke APK lacks game host", unavailable);
        }
    }

    private void enterImmersiveMode() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            final WindowInsetsController controller = getWindow().getInsetsController();
            if (controller != null) {
                controller.setSystemBarsBehavior(
                    WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
                controller.hide(WindowInsets.Type.systemBars());
            }
        }
    }
    private boolean isDarkMode() {
        return (getResources().getConfiguration().uiMode & android.content.res.Configuration.UI_MODE_NIGHT_MASK)
            == android.content.res.Configuration.UI_MODE_NIGHT_YES;
    }

    @Override public void onConfigurationChanged(android.content.res.Configuration configuration) {
        super.onConfigurationChanged(configuration);
        nativeAppearance(isDarkMode());
    }

    @Override public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (!destroyed) nativeFocus(focused);
    }
    @Override protected void onResume() {
        super.onResume();
        updateAnimationPreference();
        enterImmersiveMode();
        nativeVisibility(true);
    }
    @Override protected void onPause() {
        openKeyboardAfterFrame = false;
        nativeVisibility(false);
        super.onPause();
    }
    @Override protected void onDestroy() {
        destroyed = true;
        getContentResolver().unregisterContentObserver(animationPreferenceObserver);
        Choreographer.getInstance().removeFrameCallback(frameCallback);
        framePending.set(false);
        nativeDestroy();
        super.onDestroy();
    }

    // Called by the Rust dispatcher, including from worker threads.
    public void queueNativeWork() {
        if (!workPending.compareAndSet(false, true)) return;
        ui.post(() -> {
            workPending.set(false);
            if (!destroyed) nativeWork();
        });
    }
    private final Choreographer.FrameCallback frameCallback = frameTimeNanos -> {
        // Clear before entering Rust so a frame can request its successor.
        framePending.set(false);
        if (destroyed) return;
        nativeFrame();
        // Keyboard opening still waits for GPUI's queued frame work. Normal
        // animation and scrolling do not enqueue a keyboard check per frame.
        if (openKeyboardAfterFrame) ui.post(this::showPendingKeyboard);
    };

    private void showPendingKeyboard() {
        if (destroyed || !openKeyboardAfterFrame) return;
        openKeyboardAfterFrame = false;
        if (!nativeHasInput()) return;
        final InputMethodManager ime = getSystemService(InputMethodManager.class);
        if (ime != null) {
            ime.restartInput(view);
            ime.showSoftInput(view, InputMethodManager.SHOW_IMPLICIT);
        }
        if (pendingImeSmoke) {
            pendingImeSmoke = false;
            smokeImeConnection();
        }
    }

    private void postNativeFrame() {
        if (destroyed) { framePending.set(false); return; }
        Choreographer.getInstance().postFrameCallback(frameCallback);
    }

    public void queueNativeFrame() {
        if (!framePending.compareAndSet(false, true)) return;
        if (Looper.myLooper() == ui.getLooper()) postNativeFrame();
        else ui.post(this::postNativeFrame);
    }
    public void queueNativeFinish() { ui.post(this::finish); }

    private void startDocumentActivity(android.content.Intent intent, int request) {
        // A full document browser can show Downloads even if an OEM defaults to
        // a recent-files-only picker for an unknown Minecraft package MIME type.
        if ("*/*".equals(intent.getType()) || "application/octet-stream".equals(intent.getType())) {
            for (String browser : new String[]{"com.android.documentsui", "com.google.android.documentsui"}) {
                try {
                    startActivityForResult(new android.content.Intent(intent).setPackage(browser), request);
                    return;
                } catch (android.content.ActivityNotFoundException | SecurityException unavailable) {
                    // This Android distribution may ship only its own browser.
                }
            }
        }
        startActivityForResult(intent, request);
    }

    private String[] documentExtensions = new String[0];

    public void queueDocumentPicker(boolean multiple, String[] extensions) {
        ui.post(() -> {
            if (destroyed) return;
            documentExtensions = extensions;
            try { startDocumentActivity(DocumentPicker.choose(multiple, extensions), DocumentPicker.REQUEST); }
            catch (android.content.ActivityNotFoundException ignored) {
                nativeDocuments(null, "Android system document picker is unavailable");
            }
        });
    }

    private native void nativeExport(String name, String error);
    private String exportSource;
    private String exportName;

    public void queueDocumentExport(String source, String name, String mime) {
        ui.post(() -> {
            if (destroyed) return;
            exportSource = source;
            exportName = name;
            try { startDocumentActivity(DocumentPicker.create(name, mime), DocumentPicker.EXPORT); }
            catch (RuntimeException error) {
                exportSource = null;
                exportName = null;
                nativeExport(null, "Android save dialog is unavailable");
            }
        });
    }

    private void handleExportResult(int result, android.content.Intent data) {
        String source = exportSource;
        String name = exportName;
        exportSource = null;
        exportName = null;
        if (source == null) return;
        if (result != RESULT_OK || data == null || data.getData() == null) {
            nativeExport(null, null);
            return;
        }
        new Thread(() -> {
            try {
                final String saved = DocumentPicker.export(this, java.nio.file.Paths.get(source), data.getData(), name);
                ui.post(() -> { if (!destroyed) nativeExport(saved, null); });
            } catch (SecurityException error) {
                ui.post(() -> { if (!destroyed) nativeExport(null, "Android did not grant write access. Choose another folder, such as Documents."); });
            } catch (java.io.IOException | RuntimeException error) {
                ui.post(() -> { if (!destroyed) nativeExport(null, "Unable to write the selected document"); });
            }
        }, "GPUI SAF export").start();
    }

    @Override protected void onActivityResult(int request, int result, android.content.Intent data) {
        super.onActivityResult(request, result, data);
        if (destroyed) return;
        if (request == GAME_HOST_SMOKE) {
            hostSmokeRunning = false;
            boolean firstFrame = result == RESULT_OK && data != null
                && data.getBooleanExtra("bmcbl.host.first_frame", false);
            Log.i("BmcblGameHost", "returned to GPUI first_frame_submitted=" + firstFrame);
            return;
        }
        if (request == DocumentPicker.EXPORT) {
            handleExportResult(result, data);
            return;
        }
        if (request != DocumentPicker.REQUEST) return;
        if (result != RESULT_OK || data == null) { nativeDocuments(null, null); return; }
        final String[] extensions = documentExtensions;
        documentExtensions = new String[0];
        new Thread(() -> {
            try {
                final String[] files = DocumentPicker.importSelected(this, data, extensions);
                ui.post(() -> { if (!destroyed) nativeDocuments(files, null); });
            } catch (DocumentPicker.SelectionException error) {
                ui.post(() -> { if (!destroyed) nativeDocuments(null, error.getMessage()); });
            } catch (java.io.IOException | RuntimeException error) {
                ui.post(() -> { if (!destroyed) nativeDocuments(null, "Unable to read the selected document"); });
            }
        }, "GPUI SAF import").start();
    }


    public boolean openInstalledApplication(String applicationId) {
        final android.content.Intent intent = getPackageManager().getLaunchIntentForPackage(applicationId);
        if (intent == null) return false;
        try {
            startActivity(intent);
            return true;
        } catch (android.content.ActivityNotFoundException | SecurityException error) {
            return false;
        }
    }
    public void openExternalUrl(String target) {
        android.net.Uri uri = android.net.Uri.parse(target);
        String scheme = uri.getScheme();
        if (!"https".equalsIgnoreCase(scheme) && !"http".equalsIgnoreCase(scheme)) return;
        if (AuthBrowser.isDeviceVerificationPage(target) && AuthBrowser.openTab(this, uri)) return;
        try { startActivity(new android.content.Intent(android.content.Intent.ACTION_VIEW, uri)); }
        catch (android.content.ActivityNotFoundException | SecurityException ignored) {}
    }
    public void writeClipText(String text) {
        android.content.ClipboardManager clipboard = getSystemService(android.content.ClipboardManager.class);
        if (clipboard != null) clipboard.setPrimaryClip(android.content.ClipData.newPlainText("BMCBL", text));
    }
    public String readClipText() {
        android.content.ClipboardManager clipboard = getSystemService(android.content.ClipboardManager.class);
        if (clipboard == null) return null;
        android.content.ClipData clip = clipboard.getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) return null;
        CharSequence value = clip.getItemAt(0).getText();
        return value != null ? value.toString() : null;
    }


    private final class RenderView extends SurfaceView implements SurfaceHolder.Callback {
        private static final int MAX_TOUCH_CONTACTS = 32;
        // MotionEvent pointer IDs are small integers; a float stores them exactly.
        // Allocate only on the first simultaneous move, then reuse the snapshot.
        private float[] touchContacts;

        RenderView(Context context) {
            super(context);
            setFocusable(true);
            setFocusableInTouchMode(true);
            getHolder().addCallback(this);
        }
        @Override public void surfaceCreated(SurfaceHolder holder) {
            requestDisplayCadence(holder.getSurface());
        }

        private void requestDisplayCadence(Surface surface) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R || !surface.isValid()) return;
            final Display display = getDisplay();
            if (display == null) return;
            final Display.Mode active = display.getMode();
            float hz = active.getRefreshRate();
            for (Display.Mode mode : display.getSupportedModes()) {
                if (mode.getPhysicalWidth() == active.getPhysicalWidth()
                    && mode.getPhysicalHeight() == active.getPhysicalHeight()) {
                    hz = Math.max(hz, mode.getRefreshRate());
                }
            }
            if (!Float.isFinite(hz) || hz <= 0f) return;
            // Android 15 can cap game-category surfaces at 60 Hz without a vote.
            // A compositor hint keeps frame production driven by native VSync.
            try {
                surface.setFrameRate(hz, Surface.FRAME_RATE_COMPATIBILITY_DEFAULT);
                Log.i("BMCBLAndroid", "GPUI Surface requested " + hz + " Hz");
            } catch (IllegalStateException | IllegalArgumentException error) {
                Log.w("BMCBLAndroid", "GPUI Surface frame-rate hint was not applied", error);
            }
        }
        @Override public void surfaceChanged(SurfaceHolder holder, int format, int w, int h) {
            if (!destroyed && w > 0 && h > 0) {
                if (!nativeSurface(holder.getSurface(), w, h,
                    getResources().getDisplayMetrics().density, getFilesDir().getAbsolutePath(), getIntent().getBooleanExtra("tools_preview", false) || pendingImeSmoke, isDarkMode(), getIntent().getBooleanExtra("gpui_gles", false))) {
                    android.util.Log.e("BMCBLAndroid", "Requested GPUI renderer could not create a surface");
                }
            }
        }
        @Override public void surfaceDestroyed(SurfaceHolder holder) {
            nativeDetach();
        }
        private void touch(MotionEvent event, int index, int phase) {
            nativeTouch(event.getPointerId(index), phase, event.getX(index), event.getY(index), event.getPressure(index));
        }
        private void moveTouches(MotionEvent event) {
            final int count = event.getPointerCount();
            if (count <= 1 || count > MAX_TOUCH_CONTACTS) {
                for (int index = 0; index < count; ++index) touch(event, index, 1);
                return;
            }
            if (touchContacts == null) touchContacts = new float[4 * MAX_TOUCH_CONTACTS];
            for (int index = 0; index < count; ++index) {
                final int offset = 4 * index;
                touchContacts[offset] = event.getPointerId(index);
                touchContacts[offset + 1] = event.getX(index);
                touchContacts[offset + 2] = event.getY(index);
                touchContacts[offset + 3] = event.getPressure(index);
            }
            nativeTouchMoves(touchContacts, count);
        }
        @Override public boolean onTouchEvent(MotionEvent event) {
            switch (event.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    requestFocus();
                    // Fall through to shared pointer handling.
                case MotionEvent.ACTION_POINTER_DOWN:
                    touch(event, event.getActionIndex(), 0);
                    break;
                case MotionEvent.ACTION_MOVE:
                    moveTouches(event);
                    break;
                case MotionEvent.ACTION_POINTER_UP:
                    touch(event, event.getActionIndex(), 2);
                    break;
                case MotionEvent.ACTION_UP:
                    touch(event, event.getActionIndex(), 2);
                    openKeyboardAfterFrame = true;
                    queueNativeFrame();
                    performClick();
                    break;
                case MotionEvent.ACTION_CANCEL:
                    for (int i = 0; i < event.getPointerCount(); ++i) touch(event, i, 3);
                    break;
                default: return super.onTouchEvent(event);
            }
            return true;
        }
        @Override public boolean performClick() { super.performClick(); return true; }

        @Override public boolean onCheckIsTextEditor() { return nativeHasInput(); }
        @Override public InputConnection onCreateInputConnection(EditorInfo out) {
            long selection = nativeSelection();
            if (selection < 0) return null;
            out.inputType = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_MULTI_LINE;
            out.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI;
            out.initialSelStart = (int)(selection >>> 32);
            out.initialSelEnd = (int)selection;
            return new Editor(this);
        }
        @Override public boolean onKeyDown(int code, KeyEvent event) {
            if (nativeHasInput() && !event.isCtrlPressed() && !event.isMetaPressed()) {
                if (code == KeyEvent.KEYCODE_DEL) return new Editor(this).deleteSurroundingTextInCodePoints(1, 0);
                int unicode = event.getUnicodeChar();
                if (unicode > 0 && Character.isValidCodePoint(unicode)) {
                    return nativeEdit(0, -1, -1, new String(Character.toChars(unicode)));
                }
            }
            return super.onKeyDown(code, event);
        }
    }

    // Opt-in diagnostic for the dedicated preview Activity. Exercises the same
    // InputConnection as the Android keyboard without changing the device IME.
    private void smokeImeConnection() {
        final InputConnection input = view.onCreateInputConnection(new EditorInfo());
        final boolean composed = input != null && input.setComposingText("ni", 1);
        final long marked = nativeMarked();
        final boolean markedCorrectly = marked == 2 && "ni".equals(nativeText(0, 2));
        final boolean committed = composed && input.commitText("你🌱", 1)
            && nativeMarked() == -1 && "你🌱".equals(nativeText(0, 3));
        final boolean backspace = committed && input.deleteSurroundingTextInCodePoints(1, 0)
            && "你".equals(nativeText(0, 2));
        final boolean passed = composed && markedCorrectly && committed && backspace;
        android.util.Log.println(passed ? android.util.Log.INFO : android.util.Log.ERROR,
            "BMCBLAndroid", "GPUI IME composition/CJK/surrogate smoke " + (passed ? "PASS" : "FAIL"));
    }

    private final class Editor extends BaseInputConnection {
        Editor(RenderView view) { super(view, true); }

        private void updateSelection() {
            final long range = nativeSelection();
            final InputMethodManager ime = getSystemService(InputMethodManager.class);
            final long marked = nativeMarked();
            if (range >= 0 && ime != null) {
                ime.updateSelection(view, (int)(range >>> 32), (int)range,
                    marked < 0 ? -1 : (int)(marked >>> 32), marked < 0 ? -1 : (int)marked);
            }
        }
        @Override public CharSequence getTextBeforeCursor(int length, int flags) {
            final long range = nativeSelection();
            if (range < 0) return "";
            final int start = (int)(range >>> 32);
            return nativeText(Math.max(0, start - Math.min(8192, Math.max(0,length))), start);
        }
        @Override public CharSequence getTextAfterCursor(int length, int flags) {
            final long range = nativeSelection();
            if (range < 0) return "";
            final int end = (int)range;
            return nativeText(end, end + Math.min(8192, Math.max(0,length)));
        }
        @Override public CharSequence getSelectedText(int flags) {
            long range = nativeSelection();
            if (range < 0) return null;
            return nativeText((int)(range >>> 32), (int)range);
        }
        @Override public ExtractedText getExtractedText(ExtractedTextRequest request, int flags) {
            long range = nativeSelection();
            if (range < 0) return null;
            ExtractedText result = new ExtractedText();
            result.text = nativeText(0, Integer.MAX_VALUE);
            result.selectionStart = (int)(range >>> 32);
            result.selectionEnd = (int)range;
            return result;
        }
        @Override public boolean finishComposingText() {
            boolean ok = nativeEdit(2, -1, -1, "");
            if (ok) updateSelection();
            return ok;
        }
        @Override public boolean setComposingText(CharSequence text, int newCursorPosition) {
            boolean ok = nativeEdit(1, -1, -1, text.toString());
            if (ok) updateSelection();
            return ok;
        }
        @Override public boolean commitText(CharSequence text, int newCursorPosition) {
            boolean ok = nativeEdit(0, -1, -1, text.toString());
            if (ok) updateSelection();
            return ok;
        }
        @Override public boolean deleteSurroundingText(int before, int after) {
            if (before < 0 || after < 0) return false;
            long range = nativeSelection();
            if (range < 0) return false;
            int start = (int)(range >>> 32), end = (int)range;
            return delete(Math.max(0, start - before), (int)Math.min(Integer.MAX_VALUE, (long)end + after));
        }
        @Override public boolean deleteSurroundingTextInCodePoints(int before, int after) {
            if (before < 0 || after < 0) return false;
            final long range = nativeSelection();
            if (range < 0) return false;
            final int start = (int)(range >>> 32), end = (int)range;
            final String text = nativeText(0, Integer.MAX_VALUE);
            if (text == null || end > text.length()) return false;
            return delete(text.offsetByCodePoints(start, -Math.min(before,text.codePointCount(0,start))),
                          text.offsetByCodePoints(end, Math.min(after,text.codePointCount(end,text.length()))));
        }
        private boolean delete(int start, int end) {
            if (start == end) return true;
            boolean ok = nativeEdit(0, start, end, "");
            if (ok) updateSelection();
            return ok;
        }
    }
}
