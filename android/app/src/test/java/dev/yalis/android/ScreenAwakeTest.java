package dev.yalis.android;
import org.junit.Test;
import static org.junit.Assert.*;

public class ScreenAwakeTest {
    private static final class Hold implements ScreenAwake.Hold {
        boolean held, reject;
        int acquisitions, releases;
        long timeout;
        @Override public boolean held() { return held; }
        @Override public void acquire(long timeout) {
            acquisitions++;
            if (reject) throw new SecurityException("Unavailable");
            this.timeout = timeout; held = true;
        }
        @Override public void release() { held = false; releases++; }
    }
    @Test public void standbyConnectionKeepsScreenAwakeWithoutInputAndUsesBoundedRenewal() {
        Hold hold = new Hold(); ScreenAwake controller = new ScreenAwake(hold);
        controller.update(true, true, true, 0);
        assertTrue(hold.held); assertEquals(6000, hold.timeout);
        controller.update(true, true, true, 1000); assertEquals(1, hold.acquisitions);
        controller.update(true, true, true, 2000); assertEquals(2, hold.acquisitions);
        controller.update(true, false, true, 2001);
        assertTrue(hold.held); assertEquals(0, hold.releases);
        controller.update(true, false, true, 2000 + ScreenAwake.RECONNECT_GRACE_MS);
        assertFalse(hold.held); assertEquals(1, hold.releases);
        controller.close(); controller.update(true, true, true, 4000);
        assertEquals(2, hold.acquisitions);
    }
    @Test public void shortReconnectDoesNotDropHoldAndManualStopStillReleasesImmediately() {
        Hold hold = new Hold(); ScreenAwake controller = new ScreenAwake(hold);
        controller.update(true, false, true, 0); assertFalse(hold.held);
        controller.update(true, true, true, 1000);
        controller.update(true, false, true, 2000);
        controller.update(true, false, true, 4000);
        controller.update(true, true, true, 5000);
        assertTrue(hold.held); assertEquals(0, hold.releases);
        controller.close(); assertFalse(hold.held); assertEquals(1, hold.releases);
    }
    @Test public void transientFailureRetriesWithoutRequiringPreferenceToggle() {
        Hold hold = new Hold(); hold.reject = true;
        ScreenAwake controller = new ScreenAwake(hold);
        assertThrows(SecurityException.class, () -> controller.update(true, true, true, 0));
        controller.update(true, true, true, 1000); assertEquals(1, hold.acquisitions);
        hold.reject = false;
        controller.update(true, true, true, 5000); assertTrue(hold.held);
    }
    @Test public void preferenceOffAndManualScreenOffReleaseWithoutWakingPhone() {
        Hold hold = new Hold(); ScreenAwake controller = new ScreenAwake(hold);
        controller.update(false, true, true, 0); assertEquals(0, hold.acquisitions);
        controller.update(true, true, true, 10);
        controller.update(true, true, false, 20); assertFalse(hold.held);
        controller.update(true, true, false, 2000); assertEquals(1, hold.acquisitions);
        controller.update(true, true, true, 3000); assertTrue(hold.held);
        controller.update(false, true, true, 3001); assertFalse(hold.held);
    }
    @Test public void rejectedHoldDoesNotCreateAnAcquisitionStormAndCanRetryAfterOptOut() {
        Hold hold = new Hold(); hold.reject = true;
        ScreenAwake controller = new ScreenAwake(hold);
        assertThrows(SecurityException.class, () -> controller.update(true, true, true, 0));
        controller.update(true, true, true, 3000); assertEquals(1, hold.acquisitions);
        controller.update(false, true, true, 3001); hold.reject = false;
        controller.update(true, true, true, 3002); assertTrue(hold.held);
        controller.close(); assertFalse(hold.held);
    }
}
