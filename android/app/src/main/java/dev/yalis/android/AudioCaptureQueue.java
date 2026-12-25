package dev.yalis.android;

import dev.yalis.android.helper.AudioProtocol;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicLong;

/** Absorb short AudioRecord/IPC batches; never play an expired local backlog. */
final class AudioCaptureQueue {
    private final ArrayBlockingQueue<AudioLink.Frame> frames=new ArrayBlockingQueue<>(8);
    final AtomicLong dropped=new AtomicLong(),maxFrames=new AtomicLong(),producerGapUs=new AtomicLong(),deliveryGapUs=new AtomicLong();
    private long previousCreated,previousArrival;
    void offer(AudioLink.Frame frame){
        long now=System.nanoTime();
        if(previousCreated!=0)producerGapUs.accumulateAndGet(Math.max(0,(frame.created-previousCreated)/1000),Math::max);
        if(previousArrival!=0)deliveryGapUs.accumulateAndGet(Math.max(0,(now-previousArrival)/1000),Math::max);
        previousCreated=frame.created;previousArrival=now;
        if(!AudioProtocol.fresh(now,frame.created)){dropped.incrementAndGet();return;}
        if(!frames.offer(frame)){frames.poll();frames.offer(frame);dropped.incrementAndGet();}
        maxFrames.accumulateAndGet(frames.size(),Math::max);
    }
    AudioLink.Frame poll()throws InterruptedException{
        AudioLink.Frame frame=frames.poll(250,TimeUnit.MILLISECONDS);
        while(frame!=null&&!AudioProtocol.fresh(System.nanoTime(),frame.created)){dropped.incrementAndGet();frame=frames.poll();}
        return frame;
    }
    String metrics(){return "local_dropped_frames="+dropped+"; queue_max_frames="+maxFrames+"; producer_gap_max_us="+producerGapUs+"; delivery_gap_max_us="+deliveryGapUs;}
}
