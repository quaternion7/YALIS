package dev.yalis.android;

import dev.yalis.android.helper.AudioProtocol;
import java.io.*;
import java.net.*;
import java.util.concurrent.*;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.Test;
import static org.junit.Assert.*;

/** Real loopback framing, idle/reconnect and backpressure; no Android permissions or audio. */
public final class AudioLinkTest {
    private static final class Peer implements AutoCloseable {
        final Socket app,helper;final DataInputStream input;final DataOutputStream output;
        final AudioLink link;final AtomicInteger configurations=new AtomicInteger();
        volatile int generation,flags;volatile long delay;volatile boolean invalidAck;
        volatile Throwable failure;final Thread worker;
        Peer()throws Exception{
            try(ServerSocket listener=new ServerSocket(0,1,InetAddress.getLoopbackAddress())){
                app=new Socket(InetAddress.getLoopbackAddress(),listener.getLocalPort());helper=listener.accept();
            }
            helper.setSoTimeout(4000);input=new DataInputStream(helper.getInputStream());output=new DataOutputStream(helper.getOutputStream());
            output.writeInt(AudioProtocol.MAGIC);output.writeInt(48000);output.writeInt(2);output.writeInt(1);output.flush();
            worker=new Thread(() -> {
                try{while(!helper.isClosed()){int op=input.readUnsignedByte();
                    if(op==AudioProtocol.PING){synchronized(output){output.writeByte(AudioProtocol.PONG);output.flush();}}
                    else if(op==AudioProtocol.CONFIGURE){AudioProtocol.Configuration config=AudioProtocol.readConfiguration(input,10276);generation=config.generation;flags=config.flags;configurations.incrementAndGet();
                        synchronized(output){output.writeByte(AudioProtocol.READY);output.writeInt(generation);output.writeInt(960);output.flush();}}
                    else if(op==AudioProtocol.PCM){int gen=input.readInt();long seq=input.readLong();input.readLong();byte[] pcm=new byte[AudioProtocol.MONO_BYTES];input.readFully(pcm);
                        Thread.sleep(delay);synchronized(output){output.writeByte(AudioProtocol.INJECTED);output.writeInt(gen);output.writeLong(invalidAck?seq+1:seq);output.writeInt(480);output.writeInt(480);output.writeInt(960);output.writeLong(delay*1000);output.flush();}}
                    else throw new IOException("Unexpected command");
                }}catch(Exception error){if(!helper.isClosed()&&!(error instanceof EOFException))failure=error;}
            });worker.setDaemon(true);worker.start();link=new AudioLink(app,message -> {});
        }
        void capture(int gen,long created)throws IOException{synchronized(output){output.writeByte(AudioProtocol.CAPTURE_PCM);output.writeInt(gen);output.writeLong(created);output.writeShort(4);output.writeInt(0);output.flush();}}
        @Override public void close()throws Exception{link.close();helper.close();worker.join(2000);}
    }
    @Test public void pause_reconnect_reuses_owner_and_rejects_retired_route()throws Exception{
        try(Peer peer=new Peer()){
            int first=peer.link.configure(AudioProtocol.INJECT,10286,null);
            assertEquals(480,peer.link.inject(first,new byte[960],System.nanoTime()));
            peer.link.pause(first);assertEquals(0,peer.flags);
            Thread.sleep(650);assertTrue(peer.link.healthy()); // Lease continues while no audio device is open.
            int second=peer.link.configure(AudioProtocol.INJECT,10286,null);
            peer.link.pause(first);assertEquals(3,peer.configurations.get());
            assertEquals(0,peer.link.inject(first,new byte[960],System.nanoTime()));
            assertEquals(480,peer.link.inject(second,new byte[960],System.nanoTime()));
            assertNull(peer.failure);
        }
    }
    @Test public void microphone_waits_for_ack_and_rejects_stale_frame()throws Exception{
        try(Peer peer=new Peer()){
            int generation=peer.link.configure(AudioProtocol.INJECT,10286,null);peer.delay=120;
            long start=System.nanoTime();assertEquals(480,peer.link.inject(generation,new byte[960],start));
            assertTrue(System.nanoTime()-start>=TimeUnit.MILLISECONDS.toNanos(100));
            assertEquals(0,peer.link.inject(generation,new byte[960],start));
            assertTrue(peer.link.metrics().contains("write_us=120000"));
        }
    }
    @Test public void capture_discards_old_generation_and_old_timestamp()throws Exception{
        try(Peer peer=new Peer()){
            CountDownLatch received=new CountDownLatch(1);AtomicInteger count=new AtomicInteger();
            int generation=peer.link.configure(AudioProtocol.CAPTURE,-1,frame -> {count.incrementAndGet();received.countDown();});
            peer.capture(generation-1,System.nanoTime());peer.capture(generation,System.nanoTime()-1_000_000_000L);peer.capture(generation,System.nanoTime());
            assertTrue(received.await(2,TimeUnit.SECONDS));assertEquals(1,count.get());
        }
    }
    @Test public void wrong_ack_closes_owner_instead_of_replaying_pcm()throws Exception{
        try(Peer peer=new Peer()){
            int generation=peer.link.configure(AudioProtocol.INJECT,10286,null);peer.invalidAck=true;
            try{peer.link.inject(generation,new byte[960],System.nanoTime());fail("Wrong acknowledgement accepted");}catch(IOException expected){}
            assertFalse(peer.link.healthy());
        }
    }
}
