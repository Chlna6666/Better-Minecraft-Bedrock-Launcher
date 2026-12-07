package org.bmcbl.android;

import android.app.Activity;
import android.content.Intent;
import android.graphics.Color;
import android.os.Bundle;
import android.os.Process;
import android.util.Log;
import android.view.Gravity;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.TextView;

/** A private host for a bundled lifecycle test, never for executable code from an APK. */
public final class GameHostActivity extends Activity implements SurfaceHolder.Callback2 {
    static final String TAG = "BmcblGameHost";
    static final String FIRST_FRAME = "bmcbl.host.first_frame";
    private SurfaceHolder holder;
    private TextView status;
    private boolean resumed;
    private boolean firstFrame;
    private boolean touched;
    private boolean runtimeLoaded;

    private static native int render(Surface surface, boolean touched);

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        try {
            System.loadLibrary("bmcbl_host_fixture");
            runtimeLoaded = true;
        } catch (UnsatisfiedLinkError error) {
            Log.e(TAG, "Built-in fixture missing", error);
        }
        Log.i(TAG, "start fixture pid=" + Process.myPid());

        FrameLayout root = new FrameLayout(this);
        SurfaceView surface = new SurfaceView(this);
        surface.getHolder().addCallback(this);
        root.addView(surface);
        surface.setContentDescription("Tap to change the native test pattern");
        surface.setOnClickListener(view -> {
            touched = !touched;
            drawFrame();
        });

        status = new TextView(this);
        status.setText(runtimeLoaded ? "BMCBL host fixture: waiting for surface"
            : "BMCBL host fixture: bundled runtime unavailable");
        status.setTextColor(Color.WHITE);
        status.setBackgroundColor(0xff18202e);
        int padding = Math.round(12 * getResources().getDisplayMetrics().density);
        status.setPadding(padding, padding, padding, padding);
        FrameLayout.LayoutParams label = new FrameLayout.LayoutParams(-2, -2, Gravity.TOP | Gravity.CENTER_HORIZONTAL);
        label.topMargin = padding * 5;
        root.addView(status, label);

        Button close = new Button(this);
        close.setText("Return to BMCBL");
        close.setOnClickListener(view -> finish());
        FrameLayout.LayoutParams button = new FrameLayout.LayoutParams(-2, -2, Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL);
        button.bottomMargin = padding;
        root.addView(close, button);

        setContentView(root);
    }

    @Override protected void onResume() {
        super.onResume();
        resumed = true;
        drawFrame();
    }

    @Override protected void onPause() {
        resumed = false;
        super.onPause();
    }

    @Override public void finish() {
        setResult(firstFrame ? RESULT_OK : RESULT_CANCELED,
            new Intent().putExtra(FIRST_FRAME, firstFrame));
        super.finish();
    }

    @Override public void surfaceCreated(SurfaceHolder surface) {
        holder = surface;
    }

    @Override public void surfaceChanged(SurfaceHolder surface, int format, int width, int height) {
        drawFrame();
    }

    @Override public void surfaceRedrawNeeded(SurfaceHolder surface) {
        drawFrame();
    }

    @Override public void surfaceDestroyed(SurfaceHolder surface) {
        holder = null;
    }

    private void drawFrame() {
        if (!runtimeLoaded || !resumed || holder == null || !holder.getSurface().isValid()) return;
        int code = render(holder.getSurface(), touched);
        if (code != 0) {
            status.setText("BMCBL host fixture: native submit failed (" + code + ")");
            return;
        }
        if (!firstFrame) {
            Log.i(TAG, "first native buffer submitted pid=" + Process.myPid());
            firstFrame = true;
        }
        status.setText(touched ? "BMCBL host fixture: touch frame" : "BMCBL host fixture: native frame");
    }
}
