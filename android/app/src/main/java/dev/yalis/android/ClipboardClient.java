package dev.yalis.android;

import android.content.Context;
import android.os.SystemClock;
import dev.yalis.android.helper.*;
import io.github.muntashirakon.adb.AdbStream;
import java.io.*;
import java.net.*;
import java.security.SecureRandom;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.function.Consumer;

/** Optional worker. Neither ADB activation nor clipboard/focus RPC runs in input or UI polling. */
final class ClipboardClient implements AutoCloseable {
    record Job(long id, int operation, byte[] token, byte[] bytes) {}
    record Result(Job job, boolean success, byte[] bytes) {}
    private final Context context;
    private final Consumer<String> log;
    private final ArrayBlockingQueue<Job> jobs = new ArrayBlockingQueue<>(2);
    private final ArrayBlockingQueue<Result> results = new ArrayBlockingQueue<>(4);
    private volatile boolean stopped, ready;
    private volatile Socket socket;
    private volatile ServerSocket listener;
    private volatile AdbActivation activating;
    private final Thread worker;
    ClipboardClient(Context context, Consumer<String> log) {
        this.context = context.getApplicationContext(); this.log = log;
        worker = new Thread(this::run, "yalis-clipboard"); worker.setDaemon(true); worker.start();
    }
    boolean ready() { return ready && !stopped; }
    boolean offer(Job job) { return ready() && jobs.offer(job); }
    Result result() { return results.poll(); }
    void cancel(long id) { jobs.removeIf(job -> job.id() == id); }
    private Socket connect() throws Exception {
        byte[] random = new byte[32]; new SecureRandom().nextBytes(random);
        StringBuilder token = new StringBuilder(); for (byte b : random) token.append(String.format(java.util.Locale.ROOT, "%02x", b & 255));
        try (ServerSocket server = new ServerSocket(0, 8, InetAddress.getByName("127.0.0.1")); AdbActivation adb = new AdbActivation(context)) {
            listener = server; activating = adb; server.setSoTimeout(100);
            try (AdbStream launch = adb.activateClipboard(context, ConnectionService.settings(context).getString("debuggingAddress", ""), server.getLocalPort(), token.toString())) {
                long deadline = SystemClock.elapsedRealtime() + 10000;
                for (int rejected = 0; rejected < 8 && !stopped;) {
                    if (SystemClock.elapsedRealtime() >= deadline) throw new IOException("Clipboard activation deadline");
                    Socket candidate;
                    try { candidate = server.accept(); } catch (SocketTimeoutException ignored) { continue; }
                    boolean keep = false;
                    try {
                        socket = candidate; candidate.setTcpNoDelay(true); candidate.setSoTimeout(1500);
                        if (!candidate.getInetAddress().isLoopbackAddress()) { rejected++; continue; }
                        try { HelperAuthentication.app(candidate.getInputStream(), candidate.getOutputStream(), token.toString()); }
                        catch (Exception error) { rejected++; continue; }
                        DataInputStream input = new DataInputStream(candidate.getInputStream());
                        if (input.readInt() != ClipboardProtocol.MAGIC || input.readInt() != ClipboardProtocol.LIMIT) throw new IOException("Clipboard helper version mismatch");
                        if (stopped) throw new IOException("Clipboard activation cancelled");
                        keep = true; return candidate;
                    } finally { if (!keep) candidate.close(); }
                }
                throw new IOException("Clipboard activation cancelled");
            }
        } finally { listener = null; activating = null; }
    }
    private byte[] command(Job job) throws Exception {
        Socket current = socket;
        if (current == null) throw new IOException("Clipboard helper unavailable");
        DataOutputStream output = new DataOutputStream(current.getOutputStream());
        DataInputStream input = new DataInputStream(current.getInputStream());
        output.writeByte(job.operation());
        if (job.operation() == ClipboardProtocol.WRITE) { ClipboardProtocol.write(output, job.token()); ClipboardProtocol.write(output, job.bytes()); }
        output.flush(); int status = input.readUnsignedByte();
        byte[] bytes = ClipboardProtocol.read(input, ClipboardProtocol.LIMIT);
        if (status != 0) return null;
        if (job.operation() == ClipboardProtocol.FOCUS && bytes.length != 32) throw new IOException("Invalid focus receipt");
        return bytes;
    }
    private void run() {
        boolean reported = false;
        while (!stopped) {
            try {
                socket = connect(); ready = true;
                if (reported) log.accept("Optional clipboard helper recovered");
                reported = false;
                while (!stopped) {
                    Job job = jobs.poll(1, TimeUnit.SECONDS);
                    if (job == null) { command(new Job(0, ClipboardProtocol.PING, null, null)); continue; }
                    byte[] bytes = command(job);
                    if (!results.offer(new Result(job, bytes != null, bytes))) throw new IOException("Clipboard result backlog");
                }
            } catch (InterruptedException ignored) { return; }
            catch (Exception error) {
                if (!stopped && !reported) log.accept("Optional clipboard helper unavailable; input connection retained");
                reported = true;
            } finally {
                ready = false;
                try { Socket current = socket; if (current != null) current.close(); } catch (IOException ignored) {}
                socket = null;
                Job job; while ((job = jobs.poll()) != null) results.offer(new Result(job, false, null));
            }
            if (!stopped) try { Thread.sleep(10000); } catch (InterruptedException ignored) { return; }
        }
    }
    @Override public void close() {
        stopped = true; ready = false; worker.interrupt();
        try { Socket current = socket; if (current != null) current.close(); } catch (IOException ignored) {}
        try { ServerSocket server = listener; if (server != null) server.close(); } catch (IOException ignored) {}
        // Never wait on LibADB's potentially blocking manager lock from the UI.
        AdbActivation adb = activating;
        if (adb != null) { Thread close = new Thread(() -> { try { adb.disconnect(); } catch (Exception ignored) {} }, "yalis-clipboard-stop"); close.setDaemon(true); close.start(); }
    }
}
