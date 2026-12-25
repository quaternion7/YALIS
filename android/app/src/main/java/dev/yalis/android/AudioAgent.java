package dev.yalis.android;

import android.content.Context;
import android.os.SystemClock;
import android.util.AtomicFile;
import android.util.Base64;
import dev.yalis.android.helper.AudioProtocol;
import dev.yalis.android.helper.AudioPower;
import dev.yalis.android.helper.HelperAuthentication;
import io.github.muntashirakon.adb.AdbStream;
import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.security.SecureRandom;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;
import org.json.*;

/** Optional media owner. Enrollment, ADB, codecs and capture never share input IPC. */
final class AudioAgent implements AutoCloseable {
    static volatile String state="Off";
    private final Context context;
    private final Consumer<String> log;
    private final Thread worker;
    private volatile boolean stopped;
    private volatile Route route;
    private volatile AudioLink owner;
    private volatile Socket authenticating;
    private volatile ServerSocket listener;
    private volatile AdbActivation activating;
    private String ownerHost="";
    private int appliedLevel=-1;
    private String lastLevelError="";
    private final File directory, binary;
    AudioAgent(Context context,Consumer<String> log){
        this.context=context.getApplicationContext();this.log=log;
        directory=new File(context.getFilesDir(),"audio");binary=new File(context.getApplicationInfo().nativeLibraryDir,"libyalis_audio_worker.so");
        worker=new Thread(this::run,"yalis-audio");worker.setDaemon(true);worker.start();
    }
    private static byte[] certificate(Context context) throws Exception {
        String pem=ConnectionService.settings(context).getString("certificate","");
        return java.security.cert.CertificateFactory.getInstance("X.509").generateCertificate(new ByteArrayInputStream(pem.getBytes(StandardCharsets.US_ASCII))).getEncoded();
    }
    static String preferenceKey(Context context){
        try{
            byte[] digest=java.security.MessageDigest.getInstance("SHA-256").digest(certificate(context));
            StringBuilder key=new StringBuilder("sendAudio:");for(byte b:digest)key.append(String.format(java.util.Locale.ROOT,"%02x",b&255));return key.toString();
        }catch(Exception ignored){return "sendAudio:unconfigured";}
    }
    static String receiveKey(Context context){return preferenceKey(context).replace("sendAudio:","receiveAudio:");}
    static String levelKey(Context context){return preferenceKey(context).replace("sendAudio:","microphoneVolume:");}
    static int receiveLevel(Context context){return Math.max(0,Math.min(100,ConnectionService.settings(context).getInt(levelKey(context),100)));}
    private void updateLevel()throws IOException{
        int percent=receiveLevel(context);if(percent==appliedLevel)return;
        AtomicFile file=new AtomicFile(new File(directory,"receive-level.json"));FileOutputStream output=file.startWrite();
        try{output.write(("{\"percent\":"+percent+"}\n").getBytes(StandardCharsets.US_ASCII));file.finishWrite(output);appliedLevel=percent;}
        catch(Exception error){file.failWrite(output);throw error;}
    }
    static String targetKey(Context context){return preferenceKey(context).replace("sendAudio:","audioTarget:");}
    static String targetPackage(Context context) {
        return ConnectionService.settings(context).getString(targetKey(context), "");
    }
    static int targetUid(Context context){
        String name = targetPackage(context);
        if (name.isEmpty()) return -1;
        try{
            int uid=context.getPackageManager().getApplicationInfo(name,0).uid;
            return uid>=10000&&uid/100000==android.os.Process.myUid()/100000&&uid!=android.os.Process.myUid()?uid:-1;
        }catch(Exception ignored){return -1;}
    }
    private JSONArray identity() throws Exception {
        if(!directory.isDirectory()&&!directory.mkdirs())throw new IOException("Audio profile unavailable");
        Process child=new ProcessBuilder(binary.getAbsolutePath(),"identity",directory.getAbsolutePath()).start();
        try {
            if(!child.waitFor(8,TimeUnit.SECONDS))throw new IOException("Audio identity startup timeout");
            ByteArrayOutputStream bytes=new ByteArrayOutputStream();byte[] buffer=new byte[2048];int count;
            try(InputStream input=child.getInputStream()){while((count=input.read(buffer))!=-1){if(bytes.size()+count>16*1024)throw new IOException("Audio identity size limit");bytes.write(buffer,0,count);}}
            if(child.exitValue()!=0)throw new IOException("Audio identity unavailable");
            return new JSONObject(bytes.toString(StandardCharsets.UTF_8.name())).getJSONArray("certificate");
        } finally {child.destroyForcibly();}
    }
    private void stopRoute(){Route current=route;route=null;if(current!=null)current.close();}
    private void closeOwner(){AudioLink current=owner;owner=null;if(current!=null)current.close();}
    private void run(){
        JSONArray publicIdentity=null;String previousError="";
        while(!stopped){
            try{
                boolean enabled=ConnectionService.settings(context).getBoolean(preferenceKey(context),false);
                boolean receiveRequested=ConnectionService.settings(context).getBoolean(receiveKey(context),false);
                int target=targetUid(context);boolean receive=receiveRequested&&target>=10000;
                if(!NativeBridge.connected()) {stopRoute();if(!enabled&&!receiveRequested)closeOwner();state=(enabled||receiveRequested)?"Waiting for Host":"Off";Thread.sleep(500);continue;}
                if(publicIdentity==null)publicIdentity=identity();
                String host=Base64.encodeToString(certificate(context),Base64.NO_WRAP);
                if(!host.equals(ownerHost)){stopRoute();closeOwner();ownerHost=host;appliedLevel=-1;}
                try{updateLevel();lastLevelError="";}
                catch(IOException error){
                    String detail=error.getClass().getSimpleName()+": "+error.getMessage();
                    if(!detail.equals(lastLevelError))log.accept("Audio volume update deferred: "+detail);
                    lastLevelError=detail;
                }
                if(owner!=null&&!owner.healthy()){log.accept("Audio owner lost: "+owner.failure);stopRoute();closeOwner();}
                Route current=route;
                JSONObject offer=new JSONObject().put("certificate",publicIdentity).put("port",current==null?0:current.port).put("send",enabled).put("receive",receive);
                JSONArray peers=new JSONArray(NativeBridge.audio(new JSONObject().put("offers",new JSONObject().put(host,offer)).toString()));
                JSONObject remote=null;for(int i=0;i<peers.length();i++){JSONObject p=peers.getJSONObject(i);if(host.equals(p.getString("peer"))){remote=p;break;}}
                boolean sendReady=enabled&&remote!=null&&remote.getJSONObject("offer").getBoolean("receive");
                boolean receiveReady=receive&&remote!=null&&remote.getJSONObject("offer").getBoolean("send");
                if((!sendReady&&!receiveReady)||remote==null||remote.getJSONObject("offer").getJSONArray("certificate").length()==0){
                    stopRoute();if(!enabled&&!receiveRequested)closeOwner();state=receiveRequested&&target<10000?"Choose an installed microphone app":(enabled||receive?"Waiting for Host audio settings":"Off");
                }else{
                    String signature=remote.getJSONObject("offer").getJSONArray("certificate").toString()+":"+sendReady+":"+receiveReady+":"+(receiveReady?target:-1);
                    if(current!=null&&!current.signature.equals(signature)){stopRoute();current=null;}
                    if(current!=null&&(current.failure!=null||!current.media.isAlive()))throw new IOException(current.failure==null?"Audio process stopped":current.failure);
                    if(current==null){if(owner==null)owner=connectOwner();if(stopped){closeOwner();break;}current=new Route(remote.getJSONObject("offer").getJSONArray("certificate"),signature,sendReady,receiveReady,target);route=current;}
                    current.ping();state=current.mediaReady&&(current.pcmReady||current.injectReady)?"Streaming":"Connecting";
                }
                previousError="";Thread.sleep(500);
            }catch(InterruptedException ignored){break;}
            catch(Exception error){
                stopRoute();if(owner!=null&&!owner.healthy())closeOwner();
                String detail=String.valueOf(error.getMessage());
                state=detail.contains("debugging")?"Enable Wireless debugging to activate audio":"Retrying · "+error.getClass().getSimpleName();
                String text="Audio retry: "+error.getClass().getSimpleName()+": "+error.getMessage();
                if(!text.equals(previousError)){log.accept(text);previousError=text;}
                try{Thread.sleep(2000);}catch(InterruptedException ignored){break;}
            }
        }
        stopRoute();closeOwner();state="Off";
    }
    private final class Route implements AutoCloseable {
        final Process media;final String signature;final boolean sending,receiving;final int target;
        final AudioPower power;
        final AudioLink helper;
        final AudioCaptureQueue captured=new AudioCaptureQueue();
        volatile int generation;
        volatile int port;volatile boolean mediaReady,pcmReady,injectReady,closed;
        volatile String failure;

        Route(JSONArray certificate,String signature,boolean send,boolean receive,int target)throws Exception{
            this.signature=signature;this.sending=send;this.receiving=receive;this.target=target;this.helper=owner;
            JSONObject config=new JSONObject().put("bind","0.0.0.0:0").put("host",false).put("profile",directory.getAbsolutePath()).put("certificate",certificate)
                .put("peer",JSONObject.NULL).put("source",send?"stdin-owned":"none").put("sink",receive?"stdout-timed":"stats");
            AtomicFile file=new AtomicFile(new File(directory,"session.json"));FileOutputStream output=file.startWrite();
            try{output.write((config+"\n").getBytes(StandardCharsets.UTF_8));file.finishWrite(output);}catch(Exception error){file.failWrite(output);throw error;}
            media=new ProcessBuilder(binary.getAbsolutePath(),"--run",file.getBaseFile().getAbsolutePath()).start();
            try{media.getOutputStream().write('A');media.getOutputStream().flush();}catch(IOException error){media.destroyForcibly();throw error;}
            power=new AudioPower(context,log);
            Thread diagnostics=new Thread(() -> {
                try(BufferedReader input=new BufferedReader(new InputStreamReader(media.getErrorStream(),StandardCharsets.UTF_8))){
                    String line;while((line=input.readLine())!=null&&!closed){
                        if(line.length()>16384)break;
                        try{JSONObject e=new JSONObject(line);String event=e.optString("event");
                            if("audio_waiting".equals(event))port=e.getInt("port");
                            if("audio_media_ready".equals(event))mediaReady=true;
                            if("audio_failed".equals(event))failure="Media: "+e.optString("error");
                            log.accept("Audio worker: "+e);
                        }catch(JSONException ignored){log.accept("Audio process diagnostic unavailable");}
                    }
                }catch(IOException ignored){}
            },"yalis-audio-metrics");diagnostics.setDaemon(true);diagnostics.start();
            Thread microphone=new Thread(this::inject,"yalis-audio-microphone");microphone.setDaemon(true);microphone.start();
            Thread capture=new Thread(this::capture,"yalis-audio-capture");capture.setDaemon(true);capture.start();
        }
        private void capture(){
            try{
                long deadline=SystemClock.elapsedRealtime()+20000;
                while(!mediaReady&&!closed&&SystemClock.elapsedRealtime()<deadline)Thread.sleep(50);
                if(closed)return;if(!mediaReady)throw new IOException("Peer media readiness timeout");
                int configured=helper.configure((sending?AudioProtocol.CAPTURE:0)|(receiving?AudioProtocol.INJECT:0),receiving?target:-1,captured::offer);
                generation=configured;
                if(closed){helper.pause(configured);return;}
                injectReady=receiving;
                if(!sending){while(!closed&&media.isAlive())Thread.sleep(100);return;}
                OutputStream pcm=media.getOutputStream();long bytes=0,last=SystemClock.elapsedRealtime();
                while(!closed){AudioLink.Frame packet=captured.poll();if(packet==null)continue;
                    if(!AudioProtocol.fresh(System.nanoTime(),packet.created)){captured.dropped.incrementAndGet();continue;}
                    pcm.write(packet.pcm);pcm.flush();pcmReady=true;bytes+=packet.pcm.length;
                    if(SystemClock.elapsedRealtime()-last>=5000){log.accept("Audio capture PCM: bytes="+bytes+"; "+captured.metrics());bytes=0;last=SystemClock.elapsedRealtime();}
                }
            }catch(Exception error){if(!closed)failure="Capture: "+error.getClass().getSimpleName()+": "+error.getMessage();}
        }
        private void inject(){
            try(DataInputStream input=new DataInputStream(media.getInputStream())){
                byte[] frame=new byte[AudioProtocol.MONO_BYTES];long discarded=0,sent=0,last=SystemClock.elapsedRealtime(),maxAckUs=0,maxPipeAgeUs=0;
                while(!closed){
                    if(!receiving){if(input.read()==-1)break;continue;}
                    if(input.readInt()!=0x59504d31)throw new IOException("Microphone pipe version mismatch");
                    long created=input.readLong();input.readFully(frame);
                    maxPipeAgeUs=Math.max(maxPipeAgeUs,(System.nanoTime()-created)/1000);
                    if(!injectReady||!AudioProtocol.fresh(System.nanoTime(),created)){discarded+=frame.length;continue;}
                    long started=System.nanoTime();int count=helper.inject(generation,frame,created);
                    maxAckUs=Math.max(maxAckUs,(System.nanoTime()-started)/1000);sent+=count*2L;discarded+=frame.length-count*2L;
                    if(SystemClock.elapsedRealtime()-last>=5000){log.accept("Audio microphone PCM: bytes="+sent+"; local_discarded_bytes="+discarded+"; pipe_age_max_us="+maxPipeAgeUs+"; ack_max_us="+maxAckUs+"; "+helper.metrics());sent=0;maxAckUs=0;maxPipeAgeUs=0;last=SystemClock.elapsedRealtime();}
                }
            }catch(IOException error){if(!closed)failure="Microphone pipe: "+error.getClass().getSimpleName()+": "+error.getMessage();}
        }
        void ping()throws IOException{power.refresh();if(!helper.healthy())throw new IOException("Audio owner stopped: "+helper.failure);}
        @Override public void close(){
            closed=true;power.close();
            if(generation>0&&helper.healthy())try{helper.pause(generation);}catch(IOException error){helper.close();log.accept("Audio owner pause failed: "+error.getMessage());}
            media.destroy();
            try{media.getOutputStream().close();}catch(IOException ignored){}
            try{if(!media.waitFor(1,TimeUnit.SECONDS))media.destroyForcibly();}catch(InterruptedException ignored){media.destroyForcibly();}
        }
    }
    private AudioLink connectOwner()throws Exception{
            byte[] random=new byte[32];new SecureRandom().nextBytes(random);StringBuilder token=new StringBuilder();for(byte b:random)token.append(String.format(java.util.Locale.ROOT,"%02x",b&255));
            try(ServerSocket server=new ServerSocket(0,8,InetAddress.getByName("127.0.0.1"));AdbActivation adb=new AdbActivation(context)){
                listener=server;activating=adb;server.setSoTimeout(100);
                try(AdbStream launch=adb.activateAudio(context,ConnectionService.settings(context).getString("debuggingAddress",""),server.getLocalPort(),token.toString())){
                    long deadline=SystemClock.elapsedRealtime()+10000;
                    for(int rejected=0;rejected<8&&!stopped;){
                        if(SystemClock.elapsedRealtime()>=deadline)throw new IOException("Audio activation deadline");
                        Socket candidate;try{candidate=server.accept();}catch(SocketTimeoutException ignored){continue;}
                        boolean keep=false;
                        try{
                            authenticating=candidate;candidate.setTcpNoDelay(true);candidate.setSoTimeout(2000);
                            if(!candidate.getInetAddress().isLoopbackAddress()){rejected++;continue;}
                            try{HelperAuthentication.app(candidate.getInputStream(),candidate.getOutputStream(),token.toString());}catch(Exception error){rejected++;continue;}
                            if(stopped)throw new IOException("Audio activation cancelled");
                            AudioLink link=new AudioLink(candidate,log);keep=true;log.accept("Audio owner activated; retained across network reconnects");return link;
                        }finally{if(!keep)candidate.close();}
                    }
                    throw new IOException("Audio activation cancelled");
                }
            }finally{listener=null;activating=null;}
        }
    @Override public void close(){
        stopped=true;closeOwner();Socket socket=authenticating;if(socket!=null)try{socket.close();}catch(IOException ignored){}
        ServerSocket server=listener;if(server!=null)try{server.close();}catch(IOException ignored){}
        AdbActivation adb=activating;if(adb!=null)try{adb.close();}catch(Exception ignored){}
        stopRoute();worker.interrupt();
    }
}
