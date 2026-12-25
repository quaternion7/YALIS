package dev.yalis.android;
import org.junit.Test;
import static org.junit.Assert.*;
public final class AudioCaptureQueueTest {
    @Test public void native_batch_is_preserved_in_order_without_two_frame_queue_loss()throws Exception{
        AudioCaptureQueue queue=new AudioCaptureQueue();long created=System.nanoTime();
        for(int i=0;i<6;i++)queue.offer(new AudioLink.Frame(created,new byte[]{(byte)i}));
        for(int i=0;i<6;i++)assertEquals(i,queue.poll().pcm[0]);
        assertEquals(0,queue.dropped.get());assertEquals(6,queue.maxFrames.get());
    }
    @Test public void stalls_keep_fixed_bound_and_expired_audio_is_never_replayed()throws Exception{
        AudioCaptureQueue queue=new AudioCaptureQueue();long created=System.nanoTime();
        for(int i=0;i<12;i++)queue.offer(new AudioLink.Frame(created,new byte[]{(byte)i}));
        assertEquals(4,queue.dropped.get());assertEquals(8,queue.maxFrames.get());
        for(int i=4;i<12;i++)assertEquals(i,queue.poll().pcm[0]);
        queue.offer(new AudioLink.Frame(System.nanoTime()-100_000_000,new byte[]{99}));assertEquals(5,queue.dropped.get());
    }
}
