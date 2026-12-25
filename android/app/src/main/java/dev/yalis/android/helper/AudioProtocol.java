package dev.yalis.android.helper;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;

/** Authenticated local commands; fixed PCM sizes bound every allocation. */
public final class AudioProtocol {
    public static final int MAGIC=0x59415533, PING=0, CONFIGURE=1, STOP=2, PCM=3;
    public static final int READY=4, CAPTURE_PCM=5, INJECTED=6, PONG=7, ERROR=8;
    public static final int CAPTURE=1, INJECT=2, MONO_BYTES=960, STEREO_BYTES=1920;
    public static final long MAX_LOCAL_AGE_NS=80_000_000L;
    public static final class Configuration {
        public final int generation,flags,uid;
        Configuration(int generation,int flags,int uid){this.generation=generation;this.flags=flags;this.uid=uid;}
    }
    public static Configuration readConfiguration(DataInputStream input,int ownerUid)throws IOException {
        int generation=input.readInt(),flags=input.readUnsignedByte(),uid=input.readInt();
        if(generation<1||flags>3||((flags&INJECT)!=0&&(uid<10000||uid/100000!=ownerUid/100000||uid==ownerUid)))throw new IOException("Audio target rejected");
        if((flags&INJECT)==0&&uid!=-1)throw new IOException("Unexpected audio target");
        return new Configuration(generation,flags,uid);
    }
    public static void configure(DataOutputStream output,int generation,int flags,int uid)throws IOException {
        output.writeByte(CONFIGURE);output.writeInt(generation);output.writeByte(flags);output.writeInt(uid);output.flush();
    }
    public static boolean fresh(long now,long created){long age=now-created;return age>=0&&age<=MAX_LOCAL_AGE_NS;}
    private AudioProtocol(){}
}
