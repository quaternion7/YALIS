package dev.yalis.android;
import dev.yalis.android.helper.AudioProtocol;
import java.io.*;
import org.junit.Test;
import static org.junit.Assert.*;
public final class AudioProtocolTest {
    private AudioProtocol.Configuration config(int flags,int uid,int owner)throws IOException{
        ByteArrayOutputStream bytes=new ByteArrayOutputStream();DataOutputStream out=new DataOutputStream(bytes);
        AudioProtocol.configure(out,1,flags,uid);DataInputStream in=new DataInputStream(new ByteArrayInputStream(bytes.toByteArray()));
        assertEquals(AudioProtocol.CONFIGURE,in.readUnsignedByte());return AudioProtocol.readConfiguration(in,owner);
    }
    @Test public void directions_are_explicit_and_target_is_same_user_app()throws Exception{
        assertEquals(0,config(0,-1,10276).flags);assertEquals(3,config(3,10286,10276).flags);assertEquals(-1,config(1,-1,10276).uid);
        for(int uid:new int[]{0,1000,2000,10276,110286}){
            try{config(2,uid,10276);fail("Privileged, self or other-user target accepted");}catch(IOException expected){}
        }
        for(int flags:new int[]{4,255}){
            try{config(flags,10286,10276);fail("Invalid direction accepted");}catch(IOException expected){}
        }
        try{config(1,10286,10276);fail("Capture unexpectedly chose an injection UID");}catch(IOException expected){}
    }
    @Test public void local_freshness_rejects_future_or_stale_pcm(){
        assertTrue(AudioProtocol.fresh(100_000_000,80_000_000));
        assertFalse(AudioProtocol.fresh(100_000_000,1));
        assertFalse(AudioProtocol.fresh(100_000_000,101_000_000));
    }
}
