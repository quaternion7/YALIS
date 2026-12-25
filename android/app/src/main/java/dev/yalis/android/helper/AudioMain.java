package dev.yalis.android.helper;

import android.os.SystemClock;
import java.io.*;
import java.net.*;
import java.util.concurrent.atomic.*;

/** Separate audio owner; idle between network routes. Socket/lease death releases policies. */
public final class AudioMain {
    private static java.nio.channels.FileChannel ownerFile;
    private static java.nio.channels.FileLock ownerLock;
    public static void main(String[] args) {
        try {run(args);}
        catch(Exception error){android.util.Log.w("YALIS.Audio","Optional media owner stopped: "+error.getClass().getSimpleName());}
        finally {System.exit(0);}
    }
    private static void run(String[] args)throws Exception {
        if(android.os.Process.myUid()!=2000||args.length!=3||!args[0].matches("[0-9]{1,5}")||!args[1].matches("[0-9]{5,7}")||!args[2].matches("[a-f0-9]{64}"))throw new SecurityException("Invalid audio activation");
        int port=Integer.parseInt(args[0]),uid=Integer.parseInt(args[1]);
        if(port<1||port>65535||uid<10000)throw new SecurityException("Invalid audio application");
        android.system.Os.setsid();String path="/data/local/tmp/yalis-audio-"+uid+".lock";
        ownerFile=new FileOutputStream(path,true).getChannel();android.system.Os.chmod(path,0600);
        ownerLock=ownerFile.tryLock();if(ownerLock==null)throw new IOException("Previous audio owner exists");
        AtomicBoolean stopped=new AtomicBoolean();
        AtomicLong lease=new AtomicLong(SystemClock.uptimeMillis()+4000);
        Thread watchdog=new Thread(() -> {
            try{while(!stopped.get()&&SystemClock.uptimeMillis()<lease.get())Thread.sleep(100);}
            catch(InterruptedException ignored){return;}Runtime.getRuntime().halt(0);
        },"yalis-audio-lease");watchdog.setDaemon(true);
        Session session=null;
        try(Socket socket=new Socket()) {
            socket.connect(new InetSocketAddress("127.0.0.1",port),2000);socket.setTcpNoDelay(true);socket.setSoTimeout(2000);
            HelperAuthentication.helper(socket.getInputStream(),socket.getOutputStream(),args[2]);socket.setSoTimeout(0);
            DataInputStream input=new DataInputStream(new BufferedInputStream(socket.getInputStream(),8192));DataOutputStream output=new DataOutputStream(new BufferedOutputStream(socket.getOutputStream(),8192));Object writes=new Object();
            output.writeInt(AudioProtocol.MAGIC);output.writeInt(48000);output.writeInt(2);output.writeInt(1);output.flush();watchdog.start();
            int generation=0;byte[] pcm=new byte[AudioProtocol.MONO_BYTES];short[] samples=new short[480];
            try{while(!stopped.get()) {
                int operation=input.read();if(operation==-1||operation==AudioProtocol.STOP)break;
                lease.set(SystemClock.uptimeMillis()+4000);
                if(operation==AudioProtocol.PING){synchronized(writes){output.writeByte(AudioProtocol.PONG);output.flush();}continue;}
                if(operation==AudioProtocol.CONFIGURE) {
                    AudioProtocol.Configuration config=AudioProtocol.readConfiguration(input,uid);
                    if(config.generation<=generation)throw new IOException("Stale audio configuration");
                    if(session!=null){session.close();session=null;}
                    generation=config.generation;
                    session=new Session(config,socket,output,writes);
                    synchronized(writes){output.writeByte(AudioProtocol.READY);output.writeInt(generation);output.writeInt(session.bufferFrames());output.flush();}
                    session.start();
                }else if(operation==AudioProtocol.PCM) {
                    int gen=input.readInt();long sequence=input.readLong(),created=input.readLong();input.readFully(pcm);
                    if(gen!=generation||session==null||session.inject==null)throw new IOException("Microphone generation rejected");
                    long started=System.nanoTime();int count=0;
                    if(AudioProtocol.fresh(started,created)){
                        for(int i=0;i<samples.length;i++)samples[i]=(short)((pcm[2*i]&255)|(pcm[2*i+1]<<8));
                        count=session.inject.writeLive(samples,created);
                    }
                    synchronized(writes){output.writeByte(AudioProtocol.INJECTED);output.writeInt(gen);output.writeLong(sequence);output.writeInt(count);
                        output.writeInt(session.inject.queuedFrames());output.writeInt(session.bufferFrames());output.writeLong((System.nanoTime()-started)/1000);output.flush();}
                }else throw new IOException("Audio operation rejected");
            }}catch(Exception error){
                Throwable reason=error;for(int i=0;i<3&&reason.getCause()!=null;i++)reason=reason.getCause();
                String text=reason.getClass().getSimpleName()+": "+String.valueOf(reason.getMessage());
                byte[] bytes=text.substring(0,Math.min(256,text.length())).getBytes(java.nio.charset.StandardCharsets.UTF_8);
                if(bytes.length>512)bytes=java.util.Arrays.copyOf(bytes,512);
                try{synchronized(writes){output.writeByte(AudioProtocol.ERROR);output.writeShort(bytes.length);output.write(bytes);output.flush();}}catch(IOException ignored){}
                throw error;
            }
        }finally{stopped.set(true);watchdog.interrupt();if(session!=null)session.close();}
    }
    private static final class Session implements AutoCloseable {
        final AudioProtocol.Configuration config;
        final Socket socket;final DataOutputStream output;final Object writes;
        AudioAccess capture,inject;Thread sender;volatile boolean closed;
        Session(AudioProtocol.Configuration config,Socket socket,DataOutputStream output,Object writes)throws Exception{
            this.config=config;this.socket=socket;this.output=output;this.writes=writes;
            try{
                if((config.flags&AudioProtocol.CAPTURE)!=0)capture=AudioAccess.capture(-1);
                if((config.flags&AudioProtocol.INJECT)!=0)inject=AudioAccess.injection(config.uid);
            }catch(Exception error){close();throw error;}
        }
        int bufferFrames(){return inject==null?0:inject.bufferFrames();}
        void start(){if(capture==null)return;
            sender=new Thread(() -> {
                try{short[] frame=new short[960];byte[] bytes=new byte[AudioProtocol.STEREO_BYTES];AudioAccess source=capture;
                    while(!closed){int n=source.read(frame);long created=System.nanoTime();if(closed)break;if(n<=0)throw new IOException("Output capture failed");
                        for(int i=0;i<n;i++){bytes[i*2]=(byte)frame[i];bytes[i*2+1]=(byte)(frame[i]>>8);}
                        synchronized(writes){if(closed)break;output.writeByte(AudioProtocol.CAPTURE_PCM);output.writeInt(config.generation);
                            output.writeLong(created);output.writeShort(n*2);output.write(bytes,0,n*2);output.flush();}
                    }
                }catch(Exception error){if(!closed)try{socket.close();}catch(IOException ignored){}}
            },"yalis-audio-capture");sender.setDaemon(true);sender.start();
        }
        @Override public void close(){closed=true;if(capture!=null){capture.close();capture=null;}if(inject!=null){inject.close();inject=null;}
            if(sender!=null)try{sender.join(1000);}catch(InterruptedException error){Thread.currentThread().interrupt();}
        }
    }
}
