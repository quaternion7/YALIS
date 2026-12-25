package dev.yalis.android.helper;

import java.net.Socket;
import java.net.InetSocketAddress;
import android.os.SystemClock;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.util.concurrent.atomic.AtomicLong;

/** Independent shell reaper: a frozen UHID owner cannot keep held inputs alive. */
public final class GuardianMain {
    private static final class Owner {
        final Process child;
        final DataOutputStream output;
        final Socket socket;
        boolean retired;
        Owner(Process child, DataOutputStream output, Socket socket) { this.child = child; this.output = output; this.socket = socket; }
        synchronized void acknowledge() throws Exception { if (!retired) { output.writeByte(0); output.flush(); } }
        synchronized void retire(int receipt) {
            if (retired) return;
            retired = true;
            child.destroyForcibly();
            try {
                boolean confirmed = child.waitFor(2, java.util.concurrent.TimeUnit.SECONDS);
                // Receipt 1 means the owner was reaped; 2 never authorizes replacement.
                output.writeByte(confirmed ? receipt : 2); output.flush();
            } catch (Exception ignored) { /* EOF without a receipt is not confirmed cleanup. */ }
            try { socket.close(); } catch (Exception ignored) {}
        }
    }
    public static void main(String[] args) {
        try { run(args); }
        catch (Exception error) { android.util.Log.e("YALIS.Helper", "Guardian stopped", error); }
    }
    private static void run(String[] args) throws Exception {
        if (android.os.Process.myUid() != 2000 || args.length != 3
                || !args[0].matches("[0-9]{1,5}") || !args[1].matches("[0-9]{5,7}") || !args[2].matches("[a-f0-9]{64}"))
            throw new SecurityException("Invalid guardian activation");
        int port = Integer.parseInt(args[0]), appUid = Integer.parseInt(args[1]);
        if (port < 1 || port > 65535 || appUid < 10000) throw new SecurityException("Invalid application endpoint");
        android.system.Os.setsid();
        try (Socket socket = new Socket()) {
            socket.connect(new InetSocketAddress("127.0.0.1", port), 2000);
            socket.setSoTimeout(2000); socket.setTcpNoDelay(true);
            // No input child exists until both ends prove the private run secret.
            // In particular, an app cannot impersonate a late/reused loopback port.
            HelperAuthentication.helper(socket.getInputStream(), socket.getOutputStream(), args[2]);
            socket.setSoTimeout(0);
            DataOutputStream output = new DataOutputStream(socket.getOutputStream());
            DataInputStream input = new DataInputStream(socket.getInputStream());
            ProcessBuilder builder = new ProcessBuilder("/system/bin/app_process", "/system/bin", "--nice-name=dev.yalis.android:uhid", "dev.yalis.android.helper.UhidMain", Integer.toString(appUid));
            builder.redirectError(ProcessBuilder.Redirect.INHERIT);
            Process child = builder.start();
            Owner owner = new Owner(child, output, socket);
            AtomicLong deadline = new AtomicLong(SystemClock.elapsedRealtime() + 2000);
            Thread watchdog = new Thread(() -> {
                try {
                    while (child.isAlive()) {
                        if (SystemClock.elapsedRealtime() >= deadline.get()) {
                            owner.retire(1);
                            return;
                        }
                        Thread.sleep(5);
                    }
                } catch (Exception ignored) { owner.retire(1); }
            }, "yalis-independent-reaper");
            watchdog.setDaemon(true); watchdog.start();
            try {
                DataOutputStream childInput = new DataOutputStream(child.getOutputStream());
                DataInputStream childOutput = new DataInputStream(child.getInputStream());
                boolean held = false;
                while (true) {
                    byte[] packet = HelperProtocol.read(input);
                    if (SystemClock.elapsedRealtime() >= deadline.get()) { owner.retire(1); break; }
                    // Progress leases are separate from network freshness. A held-state
                    // owner gets 100 ms; an empty/starting owner gets scheduler grace.
                    deadline.set(SystemClock.elapsedRealtime() + (held || packet[1] == 1 || packet[0] == HelperProtocol.REPORTS ? 100 : 2000));
                    HelperProtocol.write(childInput, packet);
                    if (packet[0] == HelperProtocol.STOP) { owner.retire(0); break; }
                    if (childOutput.readUnsignedByte() != 0) throw new IllegalStateException("UHID owner rejected command");
                    if (SystemClock.elapsedRealtime() >= deadline.get()) { owner.retire(1); break; }
                    held = packet[1] == 1;
                    deadline.set(SystemClock.elapsedRealtime() + (held ? 100 : 2000));
                    owner.acknowledge();
                }
            } finally {
                owner.retire(1);
            }
        }
    }
}
