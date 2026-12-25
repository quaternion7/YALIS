package dev.yalis.audioproof;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.media.*;
import android.os.*;
import android.widget.TextView;
import java.io.File;
import java.nio.charset.StandardCharsets;
import org.json.JSONObject;

/** Temporary finite tone/recorder. Stores counters only; never saves PCM. */
public final class AudioProofActivity extends Activity {
    private volatile boolean stop;
    private TextView status;
    @Override public void onCreate(Bundle state) {
        super.onCreate(state); status = new TextView(this);status.setPadding(24,24,24,24);setContentView(status);
        getWindow().addFlags(android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        String mode=getIntent().getStringExtra("mode");status.setText("YALIS audio proof: "+mode);
        new Thread(() -> {
            try { if("tone".equals(mode))tone();else if("record".equals(mode))record();else throw new IllegalArgumentException("Explicit proof mode required"); }
            catch(Exception error){result(new JSONObject(),error.getClass().getSimpleName());}
        },"audio-proof").start();
    }
    private void tone() throws Exception {
        AudioTrack track = new AudioTrack.Builder().setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION).build())
            .setAudioFormat(new AudioFormat.Builder().setSampleRate(48000).setEncoding(AudioFormat.ENCODING_PCM_16BIT).setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).build()).setBufferSizeInBytes(19200).build();
        try {
            track.setVolume(0.15f);track.play();short[] frame=new short[960];
            for(int block=0;block<200&&!stop;block++) {
                for(int i=0;i<480;i++){double t=(block*480+i)/48000.0;frame[i*2]=(short)(1200*Math.sin(2*Math.PI*440*t));frame[i*2+1]=(short)(1200*Math.sin(2*Math.PI*660*t));}
                if(track.write(frame,0,frame.length,AudioTrack.WRITE_BLOCKING)!=frame.length)throw new java.io.IOException("Tone write failed");
            }
            Thread.sleep(250);result(new JSONObject().put("generated_seconds",2).put("pcm_saved",false),null);
        } finally {track.stop();track.release();}
    }
    @SuppressLint("MissingPermission")
    private void record() throws Exception {
        AudioRecord record = new AudioRecord.Builder().setAudioSource(MediaRecorder.AudioSource.MIC)
            .setAudioFormat(new AudioFormat.Builder().setSampleRate(48000).setEncoding(AudioFormat.ENCODING_PCM_16BIT).setChannelMask(AudioFormat.CHANNEL_IN_MONO).build())
            .setBufferSizeInBytes(Math.max(9600,AudioRecord.getMinBufferSize(48000,AudioFormat.CHANNEL_IN_MONO,AudioFormat.ENCODING_PCM_16BIT)*4)).build();
        long count=0,crossings=0;int peak=0,previous=0;double square=0;long end=SystemClock.elapsedRealtime()+4000;
        try {
            record.startRecording();short[] frame=new short[480];
            while(SystemClock.elapsedRealtime()<end&&!stop){int n=record.read(frame,0,frame.length,AudioRecord.READ_BLOCKING);if(n<=0)throw new java.io.IOException("Recorder failed");
                for(int i=0;i<n;i++){int v=frame[i];peak=Math.max(peak,Math.abs(v));square+=(double)v*v;if(previous<=0&&v>0)crossings++;previous=v;}count+=n;}
            result(new JSONObject().put("samples",count).put("peak",peak).put("rms",count>0?Math.sqrt(square/count):0).put("frequency_hz",count>0?crossings*48000.0/count:0).put("pcm_saved",false),null);
        } finally {record.stop();record.release();}
    }
    private void result(JSONObject value,String error){
        try {if(error!=null)value.put("error",error);try(java.io.FileOutputStream out=new java.io.FileOutputStream(new File(getFilesDir(),"result.json"))){out.write((value+"\n").getBytes(StandardCharsets.UTF_8));}
            runOnUiThread(() -> status.setText(value.toString( )));
        }catch(Exception ignored){android.util.Log.w("YALIS.AudioProof","Metrics unavailable");}
    }
    @Override protected void onDestroy(){stop=true;super.onDestroy();}
}
