package dev.yalis.android.helper;

import android.annotation.SuppressLint;
import android.content.Context;
import android.media.*;
import java.io.IOException;

/** Capture adapter adapted from scrcpy v5.0.1 AudioDirectCapture/AudioPlaybackCapture.
 * Copyright (C) Genymobile. Apache-2.0; see android/THIRD_PARTY.md.
 * No input/display APIs, OS defaults, recordings or desktop-controlled ADB. */
@SuppressLint({"PrivateApi", "SoonBlockedPrivateApi", "DiscouragedPrivateApi", "MissingPermission"})
public final class AudioAccess implements AutoCloseable {
    public static final int RATE = 48000;
    private AudioRecord recorder;
    private AudioTrack injector;
    private Object policy;
    private Class<?> policyType;
    private AudioManager manager;
    private long written;
    private AudioAccess() {}
    @SuppressLint("WrongConstant") // REMOTE_SUBMIX is a privileged source excluded from SDK enums.
    public static AudioAccess capture(int uid) throws Exception {
        AudioAccess access = new AudioAccess();
        try {
            Context context = ShellAudioContext.create();
            if (uid >= 10000) {
                Object mix = access.register(context, uid, false);
                access.recorder = (AudioRecord)access.policyType.getMethod("createAudioRecordSink", mix.getClass()).invoke(access.policy, mix);
            } else if (uid == -1) {
                AudioRecord.Builder builder = new AudioRecord.Builder();
                if (android.os.Build.VERSION.SDK_INT >= 31) {
                    AudioRecord.Builder.class.getMethod("setContext", Context.class).invoke(builder, context);
                }
                builder.setAudioSource(8); // REMOTE_SUBMIX: same source used by scrcpy output capture.
                builder.setAudioFormat(new AudioFormat.Builder().setSampleRate(RATE).setEncoding(AudioFormat.ENCODING_PCM_16BIT).setChannelMask(AudioFormat.CHANNEL_IN_STEREO).build());
                builder.setBufferSizeInBytes(Math.max(19200, AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT) * 8));
                access.recorder = builder.build();
            } else { throw new IOException("Capture UID rejected"); }
            if (access.recorder == null || access.recorder.getState() != AudioRecord.STATE_INITIALIZED) throw new IOException("Audio capture unavailable");
            access.recorder.startRecording(); return access;
        } catch (Exception error) { access.close(); throw error; }
    }
    /** Prototype only: replace recording input for one explicitly chosen app UID. */
    public static AudioAccess injection(int uid) throws Exception {
        if (uid < 10000) throw new IOException("Explicit recorder app UID required");
        AudioAccess access = new AudioAccess();
        try {
            Object mix = access.register(ShellAudioContext.create(), uid, true);
            access.injector = (AudioTrack)access.policyType.getMethod("createAudioTrackSource", mix.getClass()).invoke(access.policy, mix);
            if (access.injector == null || access.injector.getState() != AudioTrack.STATE_INITIALIZED) throw new IOException("Audio injection unavailable");
            access.injector.setBufferSizeInFrames(1920); // Request 40 ms; platform may clamp.
            access.injector.play(); return access;
        } catch (Exception error) { access.close(); throw error; }
    }
    private Object register(Context context, int uid, boolean injection) throws Exception {
        Class<?> ruleType = Class.forName("android.media.audiopolicy.AudioMixingRule");
        Class<?> ruleBuilderType = Class.forName("android.media.audiopolicy.AudioMixingRule$Builder");
        Object rules = ruleBuilderType.getConstructor().newInstance();
        ruleBuilderType.getMethod("setTargetMixRole", int.class).invoke(rules, ruleType.getField(injection ? "MIX_ROLE_INJECTOR" : "MIX_ROLE_PLAYERS").getInt(null));
        ruleBuilderType.getMethod("addMixRule", int.class, Object.class).invoke(rules, ruleType.getField("RULE_MATCH_UID").getInt(null), uid);
        Object rule = ruleBuilderType.getMethod("build").invoke(rules);
        Class<?> mixType = Class.forName("android.media.audiopolicy.AudioMix");
        Class<?> mixBuilderType = Class.forName("android.media.audiopolicy.AudioMix$Builder");
        Object mixes = mixBuilderType.getConstructor(ruleType).newInstance(rule);
        AudioFormat format = new AudioFormat.Builder().setSampleRate(RATE).setEncoding(AudioFormat.ENCODING_PCM_16BIT).setChannelMask(injection ? AudioFormat.CHANNEL_OUT_MONO : AudioFormat.CHANNEL_OUT_STEREO).build();
        mixBuilderType.getMethod("setFormat", AudioFormat.class).invoke(mixes, format);
        mixBuilderType.getMethod("setRouteFlags", int.class).invoke(mixes, mixType.getField("ROUTE_FLAG_LOOP_BACK").getInt(null));
        Object mix = mixBuilderType.getMethod("build").invoke(mixes);
        policyType = Class.forName("android.media.audiopolicy.AudioPolicy");
        Class<?> policyBuilderType = Class.forName("android.media.audiopolicy.AudioPolicy$Builder");
        Object policies = policyBuilderType.getConstructor(Context.class).newInstance(context);
        policyBuilderType.getMethod("addMix", mixType).invoke(policies, mix);
        policy = policyBuilderType.getMethod("build").invoke(policies);
        manager = context.getSystemService(AudioManager.class);
        int result = (Integer)AudioManager.class.getMethod("registerAudioPolicy", policyType).invoke(manager, policy);
        if (result != 0) throw new IOException("Audio policy registration rejected: " + result);
        return mix;
    }
    public int read(short[] samples) { return recorder.read(samples, 0, samples.length, AudioRecord.READ_BLOCKING); }
    public int write(short[] samples, int count) { return injector.write(samples, 0, count, AudioTrack.WRITE_BLOCKING); }
    public int bufferFrames(){return injector.getBufferSizeInFrames();}
    public int queuedFrames(){return (int)Math.max(0,Math.min(Integer.MAX_VALUE,written-Integer.toUnsignedLong(injector.getPlaybackHeadPosition())));}
    /** Never accumulate old microphone audio while the recorder/OS is stalled. */
    public int writeLive(short[] samples,long created)throws IOException {
        if(queuedFrames()>1920){injector.pause();injector.flush();written=0;injector.play();}
        int total=0;long deadline=System.nanoTime()+35_000_000L;
        while(total<samples.length&&System.nanoTime()<deadline&&AudioProtocol.fresh(System.nanoTime(),created)){
            int count=injector.write(samples,total,samples.length-total,AudioTrack.WRITE_NON_BLOCKING);
            if(count<0)throw new IOException("Microphone track write failed: "+count);
            total+=count;written+=count;
            if(count==0)try{Thread.sleep(1);}catch(InterruptedException error){Thread.currentThread().interrupt();throw new IOException("Microphone admission interrupted",error);}
        }
        return total;
    }
    @Override public void close() {
        if (recorder != null) { try { recorder.stop(); } catch (RuntimeException ignored) {} recorder.release(); recorder = null; }
        if (injector != null) { try { injector.stop(); } catch (RuntimeException ignored) {} injector.release(); injector = null; }
        if (policy != null && manager != null) {
            try { AudioManager.class.getMethod("unregisterAudioPolicy", policyType).invoke(manager, policy); }
            catch (Exception ignored) { android.util.Log.w("YALIS.Audio", "Audio policy cleanup deferred to process retirement"); }
            policy = null;
        }
    }
}
