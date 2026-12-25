package dev.yalis.android.helper;

import java.io.*;
import java.net.*;
import java.util.concurrent.atomic.AtomicLong;
import android.os.SystemClock;

/** Separate shell process. Binder or dumpsys stalls never share the UHID owner. */
public final class ClipboardMain {
    private static java.nio.channels.FileChannel ownerFile;
    private static java.nio.channels.FileLock ownerLock;
    public static void main(String[] args) {
        try { run(args); }
        catch (Exception error) { android.util.Log.w("YALIS.Clipboard", "Optional clipboard helper stopped"); }
        finally { System.exit(0); }
    }
    private static void run(String[] args) throws Exception {
        if (android.os.Process.myUid() != 2000 || args.length != 3 || !args[0].matches("[0-9]{1,5}")
                || !args[1].matches("[0-9]{5,7}") || !args[2].matches("[a-f0-9]{64}")) throw new SecurityException("Invalid clipboard activation");
        int port = Integer.parseInt(args[0]), uid = Integer.parseInt(args[1]);
        if (port < 1 || port > 65535 || uid < 10000) throw new SecurityException("Invalid application endpoint");
        android.system.Os.setsid();
        String path = "/data/local/tmp/yalis-clipboard-" + uid + ".lock";
        ownerFile = new FileOutputStream(path, true).getChannel(); android.system.Os.chmod(path, 0600);
        ownerLock = ownerFile.tryLock(); if (ownerLock == null) throw new IOException("Previous clipboard owner exists");
        try (Socket socket = new Socket()) {
            socket.connect(new InetSocketAddress("127.0.0.1", port), 2000); socket.setTcpNoDelay(true); socket.setSoTimeout(2000);
            HelperAuthentication.helper(socket.getInputStream(), socket.getOutputStream(), args[2]);
            AtomicLong until = new AtomicLong(SystemClock.elapsedRealtime() + 5000);
            Thread watchdog = new Thread(() -> {
                try { while (SystemClock.elapsedRealtime() < until.get()) Thread.sleep(100); }
                catch (InterruptedException ignored) { return; }
                Runtime.getRuntime().halt(0);
            }, "yalis-clipboard-deadline"); watchdog.setDaemon(true); watchdog.start();
            try {
                ClipboardAccess access = new ClipboardAccess();
                DataInputStream input = new DataInputStream(socket.getInputStream()); DataOutputStream output = new DataOutputStream(socket.getOutputStream());
                output.writeInt(ClipboardProtocol.MAGIC); output.writeInt(ClipboardProtocol.LIMIT); output.flush();
                while (true) {
                    int operation = input.readUnsignedByte(); until.set(SystemClock.elapsedRealtime() + 3000);
                    if (operation == ClipboardProtocol.STOP) return;
                    byte[] token = null, bytes = null;
                    if (operation == ClipboardProtocol.WRITE) { token = ClipboardProtocol.read(input, 32); bytes = ClipboardProtocol.read(input, ClipboardProtocol.LIMIT); }
                    try {
                        byte[] response;
                        switch (operation) {
                            case ClipboardProtocol.PING: response = new byte[0]; break;
                            case ClipboardProtocol.FOCUS: response = access.focus(); break;
                            case ClipboardProtocol.READ: response = access.read(); break;
                            case ClipboardProtocol.WRITE: access.write(token, bytes); response = new byte[0]; break;
                            default: throw new IOException("Clipboard operation rejected");
                        }
                        output.writeByte(0); ClipboardProtocol.write(output, response);
                    } catch (Exception error) { output.writeByte(1); ClipboardProtocol.write(output, new byte[0]); }
                    until.set(SystemClock.elapsedRealtime() + 3000);
                }
            } finally { watchdog.interrupt(); }
        }
    }
}
