package dev.yalis.android;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ServiceInfo;
import android.os.IBinder;
import android.os.ParcelFileDescriptor;
import android.util.Log;
import io.github.muntashirakon.adb.AdbStream;
import java.io.File;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONObject;

/** Android framework supplies one service instance. No exported command receiver. */
public final class ConnectionService extends Service {
    private static final Object OWNERSHIP = new Object();
    private static ConnectionService owner;
    static volatile boolean running;
    static volatile String state = "Stopped";
    static volatile String deviceRoster = "";
    private final AtomicBoolean stopping = new AtomicBoolean();
    private volatile Thread worker;
    private ScreenAwake screenAwake;
    private volatile InteractionAgent interactions;
    private volatile AudioAgent audio;
    private volatile java.net.ServerSocket listener;
    private volatile java.net.Socket authenticating;
    private static final String CHANNEL = "connection";

    static SharedPreferences settings(android.content.Context context) {
        return context.getSharedPreferences("yalis", MODE_PRIVATE);
    }
    private Notification notification() {
        PendingIntent open = PendingIntent.getActivity(this, 0, new Intent(this, MainActivity.class), PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        PendingIntent stop = PendingIntent.getService(this, 1, new Intent(this, ConnectionService.class).setAction("stop"), PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        return new Notification.Builder(this, CHANNEL).setSmallIcon(dev.yalis.android.R.drawable.ic_yalis)
            .setContentTitle("YALIS").setContentText("LAN keyboard and mouse connection")
            .setContentIntent(open).setOngoing(true).addAction(new Notification.Action.Builder(null, "Stop", stop).build()).build();
    }
    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null && "stop".equals(intent.getAction())) {
            settings(this).edit().putBoolean("resumeAfterUpdate",false).apply();
            requestStop(); return START_NOT_STICKY;
        }
        if (worker != null && worker.isAlive()) return START_NOT_STICKY;
        synchronized (OWNERSHIP) {
            // Android may recreate a Service while its old native thread is
            // still draining. Never reset that thread's stop flag or overlap it.
            if (owner != null) { state = "Previous input session is stopping"; stopSelf(); return START_NOT_STICKY; }
            owner = this;
            stopping.set(false); NativeBridge.begin(); running = true;
        }
        settings(this).edit().putBoolean("resumeAfterUpdate",true).apply();
        getSystemService(NotificationManager.class).createNotificationChannel(new NotificationChannel(CHANNEL, "Connection", NotificationManager.IMPORTANCE_LOW));
        startForeground(1, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE);
        try { screenAwake = ScreenAwake.forAndroid(this, this::record); }
        catch (RuntimeException error) { record("Screen hold unavailable: " + error.getClass().getSimpleName()); }
        try { interactions = new InteractionAgent(this, this::record); }
        catch (RuntimeException error) { record("Optional device selector unavailable; input connection retained"); }
        try { audio = new AudioAgent(this, this::record); }
        catch (RuntimeException error) { record("Optional audio unavailable; input connection retained"); }
        worker = new Thread(this::runConnection, "yalis-connection"); worker.start();
        Thread connectionOwner = worker;
        ScreenAwake awakeOwner = screenAwake;
        Thread diagnostics = new Thread(() -> {
            try {
                while (worker == connectionOwner && running && !stopping.get()) {
                    String events = NativeBridge.events();
                    if (events != null && !events.isEmpty()) for (String event : events.split("\n")) record(event);
                    if (awakeOwner != null) {
                        try { awakeOwner.update(settings(this).getBoolean("keepScreenAwake", false), NativeBridge.connected(),
                            getSystemService(android.os.PowerManager.class).isInteractive() && !getSystemService(android.app.KeyguardManager.class).isKeyguardLocked(), android.os.SystemClock.elapsedRealtime()); }
                        catch (RuntimeException error) { record("Screen hold unavailable: " + error.getClass().getSimpleName()); }
                    }
                    try { Thread.sleep(1000); } catch (InterruptedException ignored) { return; }
                }
            } finally { releaseScreen(awakeOwner); }
        }, "yalis-diagnostics"); diagnostics.setDaemon(true); diagnostics.start();
        return START_NOT_STICKY;
    }
    private void publish(String message) {
        state = message;
        record(message);
    }
    private synchronized void record(String message) {
        Log.i("YALIS", message);
        // Metadata only: never record input, pairing codes, tokens, keys or clipboard.
        try {
            File file = new File(getFilesDir(), "events.log");
            // Two bounded files retain several hours of timing/delivery metadata
            // during ordinary use, so an intermittent failure can be reported later.
            if (file.length() > 2 * 1024 * 1024) {
                File previous = new File(getFilesDir(), "events.previous.log");
                if (previous.exists() && !previous.delete()) return;
                if (!file.renameTo(previous)) return;
            }
            try (FileOutputStream output = new FileOutputStream(file, true)) {
                output.write((System.currentTimeMillis() + " " + message + "\n").getBytes(StandardCharsets.UTF_8));
            }
        } catch (Exception ignored) { Log.w("YALIS", "Event log unavailable"); }
    }
    private static String randomHex(int count) {
        byte[] data = new byte[count]; new SecureRandom().nextBytes(data);
        StringBuilder text = new StringBuilder(); for (byte b : data) text.append(String.format(java.util.Locale.ROOT, "%02x", b & 255)); return text.toString();
    }
    private int activate(AdbActivation adb, String address) throws Exception {
        String token = randomHex(32);
        java.net.ServerSocket server = new java.net.ServerSocket(0, 8, java.net.InetAddress.getByName("127.0.0.1"));
        server.setSoTimeout(100); listener = server;
        try (AdbStream launch = adb.activate(this, address, server.getLocalPort(), token)) {
            publish("Waiting for local input helper");
            // Only our fixed bootstrap writes here. Retain bounded diagnostics,
            // never interpreting shell output as an input command or receipt.
            Thread drain = new Thread(() -> {
                java.io.ByteArrayOutputStream diagnostics = new java.io.ByteArrayOutputStream();
                try {
                    byte[] buffer = new byte[1024];
                    java.io.InputStream output = launch.openInputStream();
                    int count;
                    while ((count = output.read(buffer)) != -1) {
                        diagnostics.write(buffer, 0, Math.min(count, Math.max(0, 4096 - diagnostics.size())));
                    }
                } catch (Exception ignored) { /* Keep partial diagnostics on close. */ }
                finally {
                    if (diagnostics.size() != 0) {
                        String text = new String(diagnostics.toByteArray(), StandardCharsets.UTF_8)
                            .replace(token, "[private token]")
                            .replaceAll("[0-9a-fA-F]{8,}", "[identifier]");
                        record("Input bootstrap output: " + text.replace('\n', ' ').replace('\r', ' '));
                    }
                }
            }, "yalis-bootstrap-output");
            drain.setDaemon(true); drain.start();
            long deadline = android.os.SystemClock.elapsedRealtime() + 10000;
            for (int rejected = 0; rejected < 8; rejected++) {
                try (java.net.Socket socket = acceptHelper(server, deadline)) {
                    authenticating = socket; socket.setSoTimeout(1000);
                    if (!socket.getInetAddress().isLoopbackAddress()) continue;
                    socket.setTcpNoDelay(true);
                    try { dev.yalis.android.helper.HelperAuthentication.app(socket.getInputStream(), socket.getOutputStream(), token); }
                    catch (SecurityException | java.io.IOException error) { continue; }
                    if (stopping.get()) throw new java.io.IOException("Activation cancelled");
                    return ParcelFileDescriptor.fromSocket(socket).detachFd();
                } finally { authenticating = null; }
            }
            throw new SecurityException("Helper authentication failed");
        } finally { server.close(); listener = null; adb.disconnect(); }
    }
    private java.net.Socket acceptHelper(java.net.ServerSocket server, long deadline) throws Exception {
        while (!stopping.get()) {
            long remaining = deadline - android.os.SystemClock.elapsedRealtime();
            if (remaining <= 0) throw new java.io.IOException("Local input helper activation timed out.");
            try { return server.accept(); }
            catch (java.net.SocketTimeoutException ignored) { /* Poll Stop and the absolute deadline. */ }
        }
        throw new java.io.IOException("Activation cancelled");
    }
    private void runConnection() {
        try {
            SharedPreferences saved = settings(this);
            String host = saved.getString("host", "").trim(), certificate = saved.getString("certificate", "");
            DebuggingAddress.parse(host); // The first app version uses explicit IPv4 LAN endpoints.
            if (!certificate.startsWith("-----BEGIN CERTIFICATE-----")) throw new IllegalArgumentException("Paste the host certificate before starting.");
            JSONObject config = new JSONObject().put("directory", getFilesDir().getAbsolutePath())
                .put("host", host).put("certificate", certificate).put("multi", saved.getBoolean("multi", true));
            try (AdbActivation adb = new AdbActivation(this)) {
                while (!stopping.get()) {
                    publish("Activating local input helper");
                    int fd = activate(adb, saved.getString("debuggingAddress", ""));
                    if (stopping.get()) { ParcelFileDescriptor.adoptFd(fd).close(); break; }
                    publish("Connecting to trusted host");
                    String result = NativeBridge.run(config.toString(), fd);
                    if (stopping.get()) break;
                    publish(result);
                    if (result.contains("cleanup unconfirmed")) break;
                    Thread.sleep(750);
                }
            }
        } catch (Exception error) {
            publish("Needs attention: " + error.getMessage());
        } finally {
            releaseInteractions();
            releaseScreen(screenAwake);
            synchronized (OWNERSHIP) {
                if (owner == this) { running = false; owner = null; }
            }
            if (stopping.get()) publish("Stopped");
            stopForeground(STOP_FOREGROUND_REMOVE); stopSelf();
        }
    }
    private void requestStop() {
        synchronized (OWNERSHIP) {
            stopping.set(true);
            if (owner == this) NativeBridge.stop();
        }
        releaseInteractions();
        releaseScreen(screenAwake);
        try { java.net.ServerSocket socket = listener; if (socket != null) socket.close(); } catch (Exception ignored) {}
        try { java.net.Socket socket = authenticating; if (socket != null) socket.close(); } catch (Exception ignored) {}
        Thread current = worker;
        if (current != null) current.interrupt();
        if (worker == null) stopSelf();
    }
    private void releaseInteractions() {
        AudioAgent media = audio; audio = null;
        if (media != null) media.close();
        InteractionAgent current = interactions; interactions = null;
        if (current != null) current.close();
    }
    private void releaseScreen(ScreenAwake screen) {
        if (screen != null) try { screen.close(); }
        catch (RuntimeException error) { record("Screen hold release failed: " + error.getClass().getSimpleName()); }
    }
    @Override public void onDestroy() { requestStop(); super.onDestroy(); }
    @Override public IBinder onBind(Intent intent) { return null; }
}
