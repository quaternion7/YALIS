package dev.yalis.android;

import android.content.Context;
import android.os.PowerManager;

/** Connection-owned screen hold; no display timeout, brightness or keyguard setting edits. */
final class ScreenAwake implements AutoCloseable {
    interface Hold {
        boolean held();
        void acquire(long timeoutMillis);
        void release();
    }
    private final Hold hold;
    private final java.util.function.Consumer<String> report;
    private long renewAt, retryAt, lastConnected = -1, lastUpdate = -1;
    private boolean closed;
    private String state = "Off";
    static final long RECONNECT_GRACE_MS = 15000;
    ScreenAwake(Hold hold) { this(hold, message -> {}); }
    ScreenAwake(Hold hold, java.util.function.Consumer<String> report) {
        this.hold = hold; this.report = report;
    }

    @SuppressWarnings("deprecation")
    static boolean available(Context context) {
        PowerManager power = context.getSystemService(PowerManager.class);
        return power != null && power.isWakeLockLevelSupported(PowerManager.SCREEN_BRIGHT_WAKE_LOCK);
    }

    @SuppressWarnings("deprecation")
    static ScreenAwake forAndroid(Context context, java.util.function.Consumer<String> report) {
        if (!available(context)) return null;
        // The activity flag alone cannot hold the screen across other apps.
        // Lease a background window and wake lock, without wakeup/keyguard bypass.
        PowerManager.WakeLock lock = context.getSystemService(PowerManager.class)
            .newWakeLock(PowerManager.SCREEN_BRIGHT_WAKE_LOCK, "YALIS:ConnectedScreen");
        lock.setReferenceCounted(false);
        ScreenHoldWindow window = new ScreenHoldWindow(context, report);
        return new ScreenAwake(new Hold() {
            @Override public boolean held() { return lock.isHeld() || window.requested(); }
            @Override public void acquire(long timeoutMillis) { lock.acquire(timeoutMillis); window.renew(timeoutMillis); }
            @Override public void release() { if (lock.isHeld()) lock.release(); window.release(); }
        }, report);
    }

    private void state(String next) {
        if (!state.equals(next)) { state = next; report.accept("Screen hold: " + next); }
    }

    private void release(String reason) {
        if (hold.held()) hold.release();
        renewAt = 0; retryAt = 0;
        state(reason);
    }

    synchronized void update(boolean enabled, boolean connected, boolean interactive, long now) {
        if (closed) return;
        if (lastUpdate >= 0 && now < lastUpdate) {
            lastConnected = -1;
            release("Clock reset");
        }
        long updateGap = lastUpdate < 0 ? 0 : now - lastUpdate;
        lastUpdate = now;
        if (!enabled || !interactive) {
            lastConnected = -1;
            release(enabled ? "Screen off; waiting for user wake" : "Disabled");
            return;
        }
        if (connected) lastConnected = now;
        boolean reconnecting = !connected && lastConnected >= 0 && now - lastConnected < RECONNECT_GRACE_MS;
        if (!connected && !reconnecting) { release("Disconnected"); return; }
        if (now < retryAt) return;
        boolean held = hold.held();
        if (!held || now >= renewAt) {
            try {
                // A stalled service cannot retain an unbounded screen hold.
                hold.acquire(6000);
                renewAt = now + 2000;
                retryAt = 0;
                if (!held && updateGap > 6000) report.accept("Screen hold renewal delayed; gap_ms=" + updateGap);
            } catch (RuntimeException error) {
                retryAt = now + 5000;
                state("Acquisition failed; retry scheduled");
                throw error;
            }
        }
        state(reconnecting ? "Reconnecting; grace active" : "Active");
    }

    @Override public synchronized void close() {
        closed = true;
        lastConnected = -1;
        release("Service stopped");
    }
}
