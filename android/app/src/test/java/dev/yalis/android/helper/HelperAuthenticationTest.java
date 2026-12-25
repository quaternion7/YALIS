package dev.yalis.android.helper;

import java.io.*;
import java.net.*;
import java.util.concurrent.*;
import org.junit.Test;
import static org.junit.Assert.*;

/** Actual loopback streams; no Android service, privilege or native input. */
public class HelperAuthenticationTest {
    private static final String TOKEN = "31".repeat(32), WRONG = "72".repeat(32);
    private static ServerSocket listener() throws Exception {
        ServerSocket server = new ServerSocket(0, 8, InetAddress.getByName("127.0.0.1"));
        server.setSoTimeout(1000); return server;
    }
    private static Socket connect(ServerSocket server) throws Exception {
        Socket socket = new Socket("127.0.0.1", server.getLocalPort());
        socket.setSoTimeout(1000); socket.setTcpNoDelay(true); return socket;
    }
    private static Future<Throwable> app(ExecutorService executor, ServerSocket server, boolean report, int timeout) {
        return executor.submit(() -> {
            try (Socket socket = server.accept()) {
                socket.setSoTimeout(timeout);
                HelperAuthentication.app(socket.getInputStream(), socket.getOutputStream(), TOKEN);
                if (report) {
                    assertEquals(73, socket.getInputStream().read());
                    socket.getOutputStream().write(74); socket.getOutputStream().flush();
                }
                return null;
            } catch (Exception error) { return error; }
        });
    }
    @Test public void mutualAuthenticationLeavesFramedChannelIntact() throws Exception {
        ExecutorService executor = Executors.newSingleThreadExecutor();
        try (ServerSocket server = listener(); Socket socket = connect(server)) {
            Future<Throwable> result = app(executor, server, true, 1000);
            HelperAuthentication.helper(socket.getInputStream(), socket.getOutputStream(), TOKEN);
            socket.getOutputStream().write(73); socket.getOutputStream().flush();
            assertEquals(74, socket.getInputStream().read());
            assertNull(result.get(3, TimeUnit.SECONDS));
        } finally { executor.shutdownNow(); }
    }
    @Test public void differentRunSecretCannotAuthenticate() throws Exception {
        ExecutorService executor = Executors.newSingleThreadExecutor();
        try (ServerSocket server = listener(); Socket socket = connect(server)) {
            Future<Throwable> result = app(executor, server, false, 1000);
            assertThrows(EOFException.class, () -> HelperAuthentication.helper(socket.getInputStream(), socket.getOutputStream(), WRONG));
            assertTrue(result.get(3, TimeUnit.SECONDS) instanceof SecurityException);
        } finally { executor.shutdownNow(); }
    }
    @Test public void fakeAppCannotReflectHelperProofToGainAuthority() throws Exception {
        ExecutorService executor = Executors.newSingleThreadExecutor();
        try (ServerSocket server = listener(); Socket socket = connect(server)) {
            Future<?> attacker = executor.submit(() -> {
                try (Socket accepted = server.accept()) {
                    accepted.setSoTimeout(1000);
                    accepted.getOutputStream().write(new byte[32]); accepted.getOutputStream().flush();
                    DataInputStream input = new DataInputStream(accepted.getInputStream());
                    byte[] helperNonce = new byte[32], helperProof = new byte[32];
                    input.readFully(helperNonce); input.readFully(helperProof);
                    accepted.getOutputStream().write(helperProof); accepted.getOutputStream().flush();
                } catch (IOException error) { throw new UncheckedIOException(error); }
            });
            assertThrows(SecurityException.class, () -> HelperAuthentication.helper(socket.getInputStream(), socket.getOutputStream(), TOKEN));
            attacker.get(3, TimeUnit.SECONDS);
        } finally { executor.shutdownNow(); }
    }
    @Test public void oldProofCannotBeReplayedInAnotherConnection() throws Exception {
        ExecutorService executor = Executors.newSingleThreadExecutor();
        ByteArrayOutputStream captured = new ByteArrayOutputStream();
        try (ServerSocket server = listener()) {
            try (Socket socket = connect(server)) {
                Future<Throwable> first = app(executor, server, false, 1000);
                OutputStream tee = new FilterOutputStream(socket.getOutputStream()) {
                    @Override public void write(byte[] bytes) throws IOException { captured.write(bytes); out.write(bytes); }
                };
                HelperAuthentication.helper(socket.getInputStream(), tee, TOKEN);
                assertNull(first.get(3, TimeUnit.SECONDS));
            }
            assertEquals(64, captured.size());
            try (Socket socket = connect(server)) {
                Future<Throwable> second = app(executor, server, false, 1000);
                new DataInputStream(socket.getInputStream()).readFully(new byte[32]);
                socket.getOutputStream().write(captured.toByteArray()); socket.getOutputStream().flush();
                assertTrue(second.get(3, TimeUnit.SECONDS) instanceof SecurityException);
            }
        } finally { executor.shutdownNow(); }
    }
    @Test public void partialHandshakeUsesSocketDeadline() throws Exception {
        ExecutorService executor = Executors.newSingleThreadExecutor();
        try (ServerSocket server = listener(); Socket socket = connect(server)) {
            Future<Throwable> result = app(executor, server, false, 150);
            new DataInputStream(socket.getInputStream()).readFully(new byte[32]);
            assertTrue(result.get(3, TimeUnit.SECONDS) instanceof SocketTimeoutException);
        } finally { executor.shutdownNow(); }
    }
}
