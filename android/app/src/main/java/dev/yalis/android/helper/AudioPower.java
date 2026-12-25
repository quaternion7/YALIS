package dev.yalis.android.helper;

import android.content.Context;
import android.net.wifi.WifiManager;
import android.os.PowerManager;
import android.os.SystemClock;
import java.util.function.Consumer;

/** Active media only; never wakes/unlocks the display or changes Wi-Fi settings. */
@SuppressWarnings("deprecation")
public final class AudioPower implements AutoCloseable {
    private WifiManager.WifiLock wifi;
    private PowerManager.WakeLock cpu;
    private long renewed;
    public AudioPower(Context context,Consumer<String> log){
        try{
            WifiManager manager=context.getApplicationContext().getSystemService(WifiManager.class);
            if(manager!=null){wifi=manager.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF,"YALIS:audio");wifi.setReferenceCounted(false);wifi.acquire();}
            PowerManager power=context.getSystemService(PowerManager.class);
            if(power!=null){cpu=power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK,"YALIS:audio");cpu.setReferenceCounted(false);}
            refresh();log.accept("Audio power: media CPU/Wi-Fi leases acquired");
        }catch(RuntimeException error){close();log.accept("Audio power lease unavailable: "+error.getClass().getSimpleName());}
    }
    public synchronized void refresh(){
        if(cpu!=null&&SystemClock.elapsedRealtime()-renewed>=5000){cpu.acquire(30000);renewed=SystemClock.elapsedRealtime();}
    }
    @Override public synchronized void close(){
        if(cpu!=null){try{if(cpu.isHeld())cpu.release();}catch(RuntimeException ignored){}finally{cpu=null;}}
        if(wifi!=null){try{if(wifi.isHeld())wifi.release();}catch(RuntimeException ignored){}finally{wifi=null;}}
    }
}
