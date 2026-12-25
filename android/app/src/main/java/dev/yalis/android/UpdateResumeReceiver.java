package dev.yalis.android;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/** Restore explicit running intent after an in-place update, including while locked. */
public final class UpdateResumeReceiver extends BroadcastReceiver {
    @Override public void onReceive(Context context,Intent intent){
        if(!Intent.ACTION_MY_PACKAGE_REPLACED.equals(intent.getAction()))return;
        boolean wanted=ConnectionService.settings(context).getBoolean("resumeAfterUpdate",false);
        if(!wanted){record(context,"Stopped by user; update did not start sharing");return;}
        try{context.startForegroundService(new Intent(context,ConnectionService.class));record(context,"Foreground connection resume requested");}
        catch(RuntimeException error){record(context,"Resume unavailable: "+error.getClass().getSimpleName());}
    }
    private static void record(Context context,String message){
        android.util.Log.i("YALIS",message);
        try(java.io.FileOutputStream output=new java.io.FileOutputStream(new java.io.File(context.getFilesDir(),"update-resume.log"))){
            output.write((System.currentTimeMillis()+" "+message+"\n").getBytes(java.nio.charset.StandardCharsets.UTF_8));
        }catch(java.io.IOException ignored){android.util.Log.w("YALIS","Update diagnostics unavailable");}
    }
}
