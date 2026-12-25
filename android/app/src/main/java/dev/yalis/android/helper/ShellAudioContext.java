package dev.yalis.android.helper;

import android.annotation.SuppressLint;
import android.app.*;
import android.content.*;
import android.content.pm.ApplicationInfo;
import android.os.*;
import java.lang.reflect.*;

/** Audio-only shell context, adapted from scrcpy v5.0.1 FakeContext/Workarounds.
 * Copyright (C) Genymobile. Apache-2.0; see android/THIRD_PARTY.md. */
@SuppressLint({"PrivateApi", "SoonBlockedPrivateApi", "DiscouragedPrivateApi"})
final class ShellAudioContext {
    private ShellAudioContext() {}
    private static Context cached;
    static synchronized Context create() throws Exception {
        if(cached!=null)return cached;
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
        Context context = new ContextWrapper((Context)getContext.invoke(thread)) {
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
        cached=context;return context;
    }
    private static Field field(Class<?> type, String name) throws Exception {
        Field field = type.getDeclaredField(name); field.setAccessible(true); return field;
    }
}
