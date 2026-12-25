package dev.yalis.android;

import android.app.KeyguardManager;
import android.content.Context;
import android.graphics.Color;
import android.graphics.PixelFormat;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.os.SystemClock;
import android.provider.Settings;
import android.view.Gravity;
import android.view.View;
import android.view.WindowManager;
import java.util.concurrent.atomic.AtomicLong;
import java.util.function.Consumer;

/** Connection-leased, noninteractive keep-screen-on window for background use. */
final class ScreenHoldWindow {
    private final Context context;
    private final WindowManager windows;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final AtomicLong until = new AtomicLong();
    private final Consumer<String> report;
    private View surface;
    private String outcome = "";
    ScreenHoldWindow(Context context, Consumer<String> report) {
        this.context = context.getApplicationContext(); this.report = report;
        windows = this.context.getSystemService(WindowManager.class);
    }
    boolean requested() { return until.get() != 0; }
    void renew(long timeoutMillis) {
        until.set(SystemClock.uptimeMillis() + timeoutMillis);
        main.removeCallbacks(refresh); main.post(refresh);
    }
    void release() { until.set(0); main.removeCallbacks(refresh); main.post(refresh); }
    private void status(String next) {
        if (!outcome.equals(next)) { outcome = next; report.accept("Screen window: " + next); }
    }
    private void remove() {
        if (surface != null) {
            try { windows.removeViewImmediate(surface); } catch (RuntimeException ignored) { /* System already removed it. */ }
            surface = null;
        }
    }
    private final Runnable refresh = new Runnable() {
        @Override public void run() {
            long deadline = until.get(), now = SystemClock.uptimeMillis();
            if (deadline == 0 || now >= deadline) {
                if (until.compareAndSet(deadline, 0)) { remove(); status("Released"); }
                else main.post(this);
                return;
            }
            if (!context.getSystemService(PowerManager.class).isInteractive()
                    || context.getSystemService(KeyguardManager.class).isKeyguardLocked()) {
                remove(); status("Screen off or locked; no wake requested"); return;
            }
            if (!Settings.canDrawOverlays(context)) {
                remove(); status("Display-over-other-apps permission needed for background hold"); return;
            }
            try {
                if (surface == null || !surface.isAttachedToWindow()) {
                    remove();
                    View view = new View(context); view.setBackgroundColor(Color.BLACK);
                    view.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
                    WindowManager.LayoutParams params = new WindowManager.LayoutParams(1, 1,
                        WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
                        WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON | WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                            | WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE,
                        PixelFormat.TRANSLUCENT);
                    // Keep a displayed surface for WindowManager's screen hold.
                    // It does not cover status/navigation bars or intercept touches.
                    params.gravity = Gravity.CENTER; params.alpha = .01f;
                    params.setTitle("YALIS screen hold");
                    windows.addView(view, params); surface = view;
                    status("Active");
                }
                main.postDelayed(this, Math.max(1, deadline - SystemClock.uptimeMillis()));
            } catch (RuntimeException error) { remove(); status("Unavailable: " + error.getClass().getSimpleName()); }
        }
    };
}
