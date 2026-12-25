package dev.yalis.android;

import android.app.*;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.*;
import android.util.Log;
import io.github.muntashirakon.adb.android.AdbMdns;
import java.net.Inet4Address;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;

/** Notification reply keeps Android's pairing dialog visible and its port alive. */
public final class PairingService extends Service {
    static final String START = "start", REPLY = "reply", CANCEL = "cancel", CODE = "pairing-code";
    private static final String ENDPOINT = "local-endpoint";
    static volatile boolean running;
    static volatile String status;
    private static final String CHANNEL = "pairing";
    private static final int ID = 2;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final java.util.concurrent.ExecutorService worker = Executors.newSingleThreadExecutor();
    private final AtomicBoolean busy = new AtomicBoolean();
    private volatile String endpoint;
    private AdbMdns discovery;
    private boolean destroyed;
    private final Runnable expiry = () -> finish("Pairing timed out. Tap Pair this phone to try again.");

    private Notification notification(String message, boolean reply, boolean ongoing) {
        PendingIntent open = PendingIntent.getActivity(this, 20, new Intent(this, MainActivity.class), PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        Notification.Builder builder = new Notification.Builder(this, CHANNEL).setSmallIcon(R.drawable.ic_yalis)
            .setContentTitle("YALIS wireless pairing").setContentText(message)
            .setStyle(new Notification.BigTextStyle().bigText(message)).setContentIntent(open)
            .setOnlyAlertOnce(true).setOngoing(ongoing);
        if (reply) {
            // RemoteInput requires mutability. The explicit, unexported target
            // and fixed action prevent another component from being substituted.
            PendingIntent input = PendingIntent.getService(this, 21, new Intent(this, PairingService.class).setAction(REPLY).putExtra(ENDPOINT, endpoint),
                PendingIntent.FLAG_MUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
            builder.addAction(new Notification.Action.Builder(null, "Enter pairing code", input)
                .addRemoteInput(new RemoteInput.Builder(CODE).setLabel("Six-digit pairing code").build())
                .setSemanticAction(Notification.Action.SEMANTIC_ACTION_REPLY).build());
        }
        if (ongoing) {
            PendingIntent cancel = PendingIntent.getService(this, 22, new Intent(this, PairingService.class).setAction(CANCEL), PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
            builder.addAction(new Notification.Action.Builder(null, "Cancel", cancel).build());
        }
        return builder.build();
    }
    private void update(String message, boolean reply) {
        status = message;
        getSystemService(NotificationManager.class).notify(ID, notification(message, reply, true));
    }
    private void finish(String message) {
        if (destroyed) return;
        status = message; running = false;
        stopForeground(STOP_FOREGROUND_REMOVE);
        getSystemService(NotificationManager.class).notify(ID, notification(message, false, false));
        stopSelf();
    }
    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        String action = intent == null ? "" : intent.getAction();
        if (CANCEL.equals(action)) { finish("Pairing cancelled"); return START_NOT_STICKY; }
        if (REPLY.equals(action) && endpoint == null) {
            // A notification may outlive its service. Retain its local endpoint
            // so a process restart does not discard the user's valid reply.
            try {
                String saved = intent.getStringExtra(ENDPOINT);
                if (saved != null) { DebuggingAddress.parse(saved).requireLocalDevice(); endpoint = saved; }
            } catch (Exception ignored) { /* Fresh local discovery remains available. */ }
        }
        if (discovery == null) {
            if (ConnectionService.running) { stopSelf(); return START_NOT_STICKY; }
            running = true;
            getSystemService(NotificationManager.class).createNotificationChannel(new NotificationChannel(CHANNEL, "Wireless pairing", NotificationManager.IMPORTANCE_LOW));
            status = "Open Wireless debugging, then Pair device with pairing code. Keep that dialog open.";
            startForeground(ID, notification(status, false, true), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE);
            discovery = new AdbMdns(this, AdbMdns.SERVICE_TYPE_TLS_PAIRING, (host, port) -> {
                if (!(host instanceof Inet4Address) || port < 1) return;
                try {
                    String value = host.getHostAddress() + ":" + port;
                    DebuggingAddress.parse(value).requireLocalDevice();
                    endpoint = value;
                    main.post(() -> { if (!destroyed && !busy.get()) update("Keep the pairing dialog open. Reply here with its six-digit code.", true); });
                } catch (Exception ignored) { /* Never pair with a remote device. */ }
            });
            discovery.start(); main.postDelayed(expiry, 300000);
        }
        if (REPLY.equals(action)) {
            Bundle result = RemoteInput.getResultsFromIntent(intent);
            CharSequence value = result == null ? null : result.getCharSequence(CODE);
            String code = value == null ? "" : value.toString().replaceAll("\\s", "");
            if (!code.matches("[0-9]{6}") || endpoint == null) {
                update("Open the pairing dialog and reply with its six-digit code.", endpoint != null);
            } else if (busy.compareAndSet(false, true)) {
                String address = endpoint;
                update("Pairing with this phone", false);
                worker.execute(() -> {
                    try (AdbActivation adb = new AdbActivation(this)) {
                        adb.pairLocal(address, code);
                        ConnectionService.settings(this).edit().putBoolean("debuggingPaired", true).apply();
                        main.post(() -> finish("Paired. Return to YALIS and configure the trusted host."));
                    } catch (Exception | LinkageError error) {
                        Log.w("YALIS", "Local pairing failed: " + error.getClass().getSimpleName());
                        main.post(() -> { if (!destroyed) { busy.set(false); update("Pairing failed. Keep the current dialog open and try its code again.", endpoint != null); } });
                    }
                });
            }
        }
        return START_NOT_STICKY;
    }
    @Override public void onDestroy() {
        destroyed = true; running = false;
        main.removeCallbacks(expiry);
        if (discovery != null) discovery.stop();
        worker.shutdownNow();
        super.onDestroy();
    }
    @Override public IBinder onBind(Intent intent) { return null; }
}
