package org.bmcbl.android;

import android.app.Activity;
import android.graphics.Color;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.view.Gravity;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicInteger;

/** Android renderer preview, not the desktop launcher or the GPUI widget tree. */
public final class PreviewActivity extends Activity {
    static { System.loadLibrary("bmcbl_android_preview"); }

    private static native int nativeOpen(android.view.Surface surface, int backend, int width, int height);
    private static native void nativeClose();

    private final AtomicInteger generation = new AtomicInteger();
    private HandlerThread owner;
    private Handler render;
    private FrameLayout surfaceSlot;
    private TextView status;
    private int backend;

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        owner = new HandlerThread("BMCBL GPU");
        owner.start();
        render = new Handler(owner.getLooper());

        final LinearLayout page = new LinearLayout(this);
        page.setOrientation(LinearLayout.VERTICAL);
        page.setBackgroundColor(Color.rgb(9, 16, 29));
        page.setPadding(dp(20), dp(16), dp(20), dp(12));
        page.addView(label("BMCBL", 28, 0xfff1f5ff));
        page.addView(label("Android renderer preview", 16, 0xffa1b5d7));
        final LinearLayout actions = new LinearLayout(this);
        actions.setGravity(Gravity.CENTER_VERTICAL);
        addButton(actions, "OpenGL ES", 0);
        addButton(actions, "Vulkan", 1);
        page.addView(actions);
        final Button gpui = new Button(this);
        gpui.setText("Open GPUI Window (Vulkan)");
        gpui.setOnClickListener(ignored -> startActivity(new android.content.Intent(this, GpuiActivity.class)));
        page.addView(gpui);

        status = label("", 14, 0xffa1b5d7);
        status.setMinHeight(dp(36));
        page.addView(status);
        surfaceSlot = new FrameLayout(this);
        page.addView(surfaceSlot, new LinearLayout.LayoutParams(-1, 0, 1f));
        setContentView(page);
        backend = state != null ? state.getInt("backend") :
            ("vulkan".equals(getIntent().getStringExtra("backend")) ? 1 : 0);
        select(backend);
    }

    private void addButton(LinearLayout row, String title, int backend) {
        final Button button = new Button(this);
        button.setText(title);
        button.setOnClickListener(view -> select(backend));
        row.addView(button, new LinearLayout.LayoutParams(0, -2, 1f));
    }

    @Override protected void onSaveInstanceState(Bundle state) {
        state.putInt("backend", backend);
        super.onSaveInstanceState(state);
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }

    private TextView label(String text, int size, int color) {
        final TextView view = new TextView(this);
        view.setText(text);
        view.setTextSize(size);
        view.setTextColor(color);
        return view;
    }

    private void select(int selected) {
        backend = selected;
        final String name = selected == 0 ? "OpenGL ES" : "Vulkan / Nova-GFX";
        surfaceSlot.removeAllViews();
        status.setText(name + " • Starting");
        final SurfaceView view = new SurfaceView(this);
        view.getHolder().addCallback(new SurfaceHolder.Callback() {
            @Override public void surfaceCreated(SurfaceHolder holder) {}

            @Override public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {
                final int token = generation.incrementAndGet();
                final android.view.Surface surface = holder.getSurface();
                render.post(() -> {
                    if (generation.get() != token || !surface.isValid()) return;
                    final int outcome = nativeOpen(surface, selected, width, height);
                    runOnUiThread(() -> {
                        if (generation.get() == token) {
                            status.setText(outcome == 0 ? name + " • Frame submitted" :
                                name + " • Failed (BMCBLAndroid logcat)");
                        }
                    });
                });
            }

            @Override public void surfaceDestroyed(SurfaceHolder holder) {
                stopSurface();
            }
        });
        surfaceSlot.addView(view, new FrameLayout.LayoutParams(-1, -1));
    }

    private void stopSurface() {
        generation.incrementAndGet();
        final CountDownLatch released = new CountDownLatch(1);
        render.post(() -> {
            try { nativeClose(); }
            finally { released.countDown(); }
        });
        // Android may recycle Surface as soon as its callback returns.
        boolean interrupted = false;
        while (true) {
            try { released.await(); break; }
            catch (InterruptedException e) { interrupted = true; }
        }
        if (interrupted) Thread.currentThread().interrupt();
    }

    @Override protected void onDestroy() {
        surfaceSlot.removeAllViews();
        stopSurface();
        owner.quitSafely();
        super.onDestroy();
    }
}
