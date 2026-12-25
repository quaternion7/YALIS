package dev.yalis.android.helper;

import android.annotation.SuppressLint;
import android.app.*;
import android.content.*;
import android.content.pm.ApplicationInfo;
import android.os.*;
import java.io.*;
import java.lang.reflect.*;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.TimeUnit;

/** Clipboard-only adaptation of scrcpy v5.0.1 FakeContext/Workarounds.
 * Copyright (C) Genymobile. Apache-2.0; see android/THIRD_PARTY.md.
 * No listeners, content-provider access, display control or input APIs. */
@SuppressLint({"PrivateApi", "SoonBlockedPrivateApi", "DiscouragedPrivateApi"})
final class ClipboardAccess {
    private final Context context;
    private final android.content.ClipboardManager clipboard;
    ClipboardAccess() throws Exception {
        if (Looper.myLooper() == null) Looper.prepareMainLooper();
        Class<?> type = Class.forName("android.app.ActivityThread");
        Constructor<?> constructor = type.getDeclaredConstructor(); constructor.setAccessible(true);
        Object thread = constructor.newInstance();
        field(type, "sCurrentActivityThread").set(null, thread);
        field(type, "mSystemThread").setBoolean(thread, true);
        if (Build.VERSION.SDK_INT >= 31) {
            Class<?> configuration = Class.forName("android.app.ConfigurationController");
            Constructor<?> create = configuration.getDeclaredConstructor(Class.forName("android.app.ActivityThreadInternal"));
            create.setAccessible(true); field(type, "mConfigurationController").set(thread, create.newInstance(thread));
        }
        Class<?> bind = Class.forName("android.app.ActivityThread$AppBindData");
        Constructor<?> createBind = bind.getDeclaredConstructor(); createBind.setAccessible(true);
        Object data = createBind.newInstance(); ApplicationInfo info = new ApplicationInfo(); info.packageName = "com.android.shell";
        field(bind, "appInfo").set(data, info); field(type, "mBoundApplication").set(thread, data);
        Method getContext = type.getDeclaredMethod("getSystemContext"); getContext.setAccessible(true);
        context = new ContextWrapper((Context)getContext.invoke(thread)) {
            @Override public String getPackageName() { return "com.android.shell"; }
            @Override public String getOpPackageName() { return "com.android.shell"; }
            @Override public Context getApplicationContext() { return this; }
            @Override public Context createPackageContext(String name, int flags) { return this; }
            @android.annotation.TargetApi(31)
            @Override public AttributionSource getAttributionSource() {
                return new AttributionSource.Builder(2000).setPackageName("com.android.shell").build();
            }
            @Override public int getDeviceId() { return 0; }
        };
        field(type, "mInitialApplication").set(thread, Instrumentation.newApplication(Application.class, context));
        clipboard = (android.content.ClipboardManager)context.getSystemService(Context.CLIPBOARD_SERVICE);
        if (clipboard == null) throw new IOException("Clipboard service unavailable");
        field(clipboard.getClass(), "mContext").set(clipboard, context);
    }
    private static Field field(Class<?> type, String name) throws Exception {
        Field field = type.getDeclaredField(name); field.setAccessible(true); return field;
    }
    private void unlocked() throws IOException {
        if (!context.getSystemService(PowerManager.class).isInteractive()
                || context.getSystemService(KeyguardManager.class).isKeyguardLocked()) throw new IOException("Clipboard requires an unlocked screen");
    }
    byte[] read() throws Exception {
        unlocked(); ClipData data = clipboard.getPrimaryClip();
        if (data == null || data.getItemCount() != 1 || data.getItemAt(0).getText() == null
                || data.getItemAt(0).getUri() != null || data.getItemAt(0).getIntent() != null) throw new IOException("Clipboard is not plain text");
        return ClipboardProtocol.bytes(data.getItemAt(0).getText());
    }
    byte[] focus() throws Exception {
        unlocked();
        java.lang.Process process = new ProcessBuilder("/system/bin/dumpsys", "window", "displays").redirectErrorStream(true).start();
        Thread deadline = new Thread(() -> {
            try { if (!process.waitFor(1000, TimeUnit.MILLISECONDS)) process.destroyForcibly(); }
            catch (InterruptedException ignored) { process.destroyForcibly(); }
        }, "yalis-focus-deadline"); deadline.setDaemon(true); deadline.start();
        try (InputStream input = process.getInputStream(); ByteArrayOutputStream bytes = new ByteArrayOutputStream()) {
            byte[] buffer = new byte[4096]; int count;
            while ((count = input.read(buffer)) != -1) {
                if (count > ClipboardProtocol.LIMIT - bytes.size()) throw new IOException("Focus metadata size limit");
                bytes.write(buffer, 0, count);
            }
            if (!process.waitFor(1000, TimeUnit.MILLISECONDS) || process.exitValue() != 0) throw new IOException("Focus query failed");
            return ClipboardProtocol.focusToken(new String(bytes.toByteArray(), StandardCharsets.UTF_8));
        } finally { process.destroyForcibly(); deadline.interrupt(); }
    }
    void write(byte[] expected, byte[] bytes) throws Exception {
        if (expected.length != 32 || !java.security.MessageDigest.isEqual(expected, focus())) throw new IOException("Paste window changed");
        String text = ClipboardProtocol.text(bytes);
        clipboard.setPrimaryClip(ClipData.newPlainText("YALIS", text));
        if (!java.security.MessageDigest.isEqual(expected, focus())) throw new IOException("Paste window changed");
    }
}
