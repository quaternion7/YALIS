package dev.yalis.android;

import dev.yalis.android.helper.AudioProtocol;
import java.io.*;
import java.net.Socket;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;

/** Authenticated local owner survives media reconnects. One microphone frame in flight. */
final class AudioLink implements AutoCloseable {
    static final class Frame {
        final long created; final byte[] pcm;
        Frame(long created,byte[] pcm){this.created=created;this.pcm=pcm;}
    }
    private final Socket socket;
    private final DataInputStream input;
    private final DataOutputStream output;
    private final Object writes=new Object(),commands=new Object(),replies=new Object();
    private final Consumer<String> log;
    private final Thread reader,heartbeat;
    private volatile boolean closed;
    volatile String failure;
    private volatile int generation;
    private volatile Consumer<Frame> capture;
    private int ready,accepted,queued,bufferFrames;
    private volatile long sequence;
    private long ack,writeUs;
    AudioLink(Socket socket,Consumer<String> log)throws IOException {
        this.socket=socket;this.log=log;
        socket.setTcpNoDelay(true);socket.setSoTimeout(3000);
        input=new DataInputStream(new BufferedInputStream(socket.getInputStream(),8192));output=new DataOutputStream(new BufferedOutputStream(socket.getOutputStream(),8192));
        if(input.readInt()!=AudioProtocol.MAGIC||input.readInt()!=48000||input.readInt()!=2||input.readInt()!=1)throw new IOException("Audio helper version mismatch");
        reader=new Thread(this::read,"yalis-audio-local-reader");reader.setDaemon(true);
        heartbeat=new Thread(() -> {
            try{while(!closed){synchronized(writes){output.writeByte(AudioProtocol.PING);output.flush();}Thread.sleep(500);}}
            catch(Exception error){fail(error);}
        },"yalis-audio-local-lease");heartbeat.setDaemon(true);reader.start();heartbeat.start();
    }
    private void check()throws IOException {if(closed)throw new IOException(failure==null?"Audio owner closed":failure);}
    private void await(java.util.function.BooleanSupplier done)throws IOException {
        long deadline=System.nanoTime()+TimeUnit.SECONDS.toNanos(3);
        synchronized(replies){while(!done.getAsBoolean()){check();long remaining=deadline-System.nanoTime();
            if(remaining<=0){IOException error=new IOException("Audio owner reply timeout");fail(error);throw error;}
            try{TimeUnit.NANOSECONDS.timedWait(replies,remaining);}catch(InterruptedException error){Thread.currentThread().interrupt();throw new IOException("Audio owner interrupted",error);}
        }check();}
    }
    int configure(int flags,int uid,Consumer<Frame> sink)throws IOException {
        synchronized(commands){check();capture=null;int next=++generation;
            synchronized(writes){AudioProtocol.configure(output,next,flags,uid);}
            await(() -> ready==next);capture=sink;
            log.accept("Audio owner configured: generation="+next+"; flags="+flags+"; track_buffer_frames="+bufferFrames);
            return next;
        }
    }
    void pause(int expected)throws IOException {
        synchronized(commands){if(expected==generation)configure(0,-1,null);}
    }
    /** Caller continuously drains the native pipe; old local PCM never gets a new deadline. */
    int inject(int expected,byte[] frame,long created)throws IOException {
        synchronized(commands){check();if(frame.length!=AudioProtocol.MONO_BYTES)throw new IOException("Microphone frame size rejected");if(expected!=generation||!AudioProtocol.fresh(System.nanoTime(),created))return 0;
            long next=++sequence;
            synchronized(writes){output.writeByte(AudioProtocol.PCM);output.writeInt(expected);output.writeLong(next);output.writeLong(created);output.write(frame);output.flush();}
            await(() -> ack==next);return accepted;
        }
    }
    String metrics(){synchronized(replies){return "track_queued_frames="+queued+"; track_buffer_frames="+bufferFrames+"; write_us="+writeUs;}}
    boolean healthy(){return !closed;}
    private void read(){
        try{while(!closed){int operation=input.readUnsignedByte();
            if(operation==AudioProtocol.PONG)continue;
            if(operation==AudioProtocol.READY){int gen=input.readInt(),buffer=input.readInt();
                synchronized(replies){if(gen!=generation)throw new IOException("Unexpected audio configuration reply");bufferFrames=buffer;ready=gen;replies.notifyAll();}
            }else if(operation==AudioProtocol.CAPTURE_PCM){int gen=input.readInt();long created=input.readLong();int length=input.readUnsignedShort();
                if(length<4||length>AudioProtocol.STEREO_BYTES||length%4!=0)throw new IOException("Audio capture size rejected");
                byte[] bytes=new byte[length];input.readFully(bytes);Consumer<Frame> sink=capture;
                if(gen==generation&&sink!=null&&AudioProtocol.fresh(System.nanoTime(),created))sink.accept(new Frame(created,bytes));
            }else if(operation==AudioProtocol.INJECTED){int gen=input.readInt();long id=input.readLong();int count=input.readInt(),depth=input.readInt(),buffer=input.readInt();long elapsed=input.readLong();
                if(count<0||count>480||depth<0||buffer<0||elapsed<0)throw new IOException("Invalid microphone acknowledgement");
                synchronized(replies){if(gen!=generation||id!=sequence)throw new IOException("Unexpected microphone acknowledgement");accepted=count;queued=depth;bufferFrames=buffer;writeUs=elapsed;ack=id;replies.notifyAll();}
            }else if(operation==AudioProtocol.ERROR){int length=input.readUnsignedShort();
                if(length<1||length>512)throw new IOException("Audio error size rejected");
                byte[] bytes=new byte[length];input.readFully(bytes);throw new IOException("Audio helper: "+new String(bytes,java.nio.charset.StandardCharsets.UTF_8));
            }else throw new IOException("Audio reply rejected");
        }}catch(Exception error){fail(error);}
    }
    private void fail(Exception error){if(!closed){failure=error.getClass().getSimpleName()+": "+error.getMessage();close();}}
    @Override public void close(){closed=true;capture=null;try{socket.close();}catch(IOException ignored){}synchronized(replies){replies.notifyAll();}if(heartbeat!=null)heartbeat.interrupt();}
}
