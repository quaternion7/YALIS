package dev.yalis.android.helper;

import java.net.Socket;
import java.io.*;
import java.lang.reflect.Constructor;
import java.lang.reflect.Method;
import java.util.concurrent.TimeUnit;
import org.junit.Test;
import static org.junit.Assert.*;

/** Exercises real child reaping on the build host; no UHID or phone is accessed. */
public class GuardianOwnerTest {
    private static Object owner(Process child, ByteArrayOutputStream receipt) throws Exception {
        Class<?> type = Class.forName("dev.yalis.android.helper.GuardianMain$Owner");
        Constructor<?> constructor = type.getDeclaredConstructor(Process.class, DataOutputStream.class, Socket.class);
        constructor.setAccessible(true);
        return constructor.newInstance(child, new DataOutputStream(receipt), new Socket());
    }
    private static void call(Object owner, String method, Integer receipt) throws Exception {
        Method action = receipt == null ? owner.getClass().getDeclaredMethod(method) : owner.getClass().getDeclaredMethod(method, int.class);
        action.setAccessible(true);
        if (receipt == null) action.invoke(owner); else action.invoke(owner, receipt);
    }
    @Test public void reapsRealStalledChildBeforeCleanupReceiptAndRejectsLateAck() throws Exception {
        Process child = new ProcessBuilder("sh", "-c", "exec cat").start();
        try {
            ByteArrayOutputStream receipt = new ByteArrayOutputStream(); Object owner = owner(child, receipt);
            call(owner, "retire", 1);
            assertFalse(child.isAlive()); assertArrayEquals(new byte[]{1}, receipt.toByteArray());
            call(owner, "acknowledge", null); call(owner, "retire", 0);
            assertArrayEquals(new byte[]{1}, receipt.toByteArray());
        } finally { child.destroyForcibly(); child.waitFor(2, TimeUnit.SECONDS); }
    }
    @Test public void normalStopAcknowledgesOnlyAfterChildExit() throws Exception {
        Process child = new ProcessBuilder("sh", "-c", "exec cat").start();
        try {
            ByteArrayOutputStream receipt = new ByteArrayOutputStream(); Object owner = owner(child, receipt);
            call(owner, "retire", 0);
            assertFalse(child.isAlive()); assertArrayEquals(new byte[]{0}, receipt.toByteArray());
        } finally { child.destroyForcibly(); child.waitFor(2, TimeUnit.SECONDS); }
    }
    @Test public void unconfirmedExitCannotProduceCleanupAuthority() throws Exception {
        Process child = new Process() {
            @Override public OutputStream getOutputStream() { return new ByteArrayOutputStream(); }
            @Override public InputStream getInputStream() { return new ByteArrayInputStream(new byte[0]); }
            @Override public InputStream getErrorStream() { return getInputStream(); }
            @Override public int waitFor() { throw new IllegalStateException("Still alive"); }
            @Override public boolean waitFor(long timeout, TimeUnit unit) { return false; }
            @Override public int exitValue() { throw new IllegalThreadStateException("Still alive"); }
            @Override public void destroy() {}
            @Override public Process destroyForcibly() { return this; }
        };
        ByteArrayOutputStream receipt = new ByteArrayOutputStream(); Object owner = owner(child, receipt);
        call(owner, "retire", 1); assertArrayEquals(new byte[]{2}, receipt.toByteArray());
    }
}
