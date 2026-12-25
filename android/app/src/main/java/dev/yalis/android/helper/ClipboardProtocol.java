package dev.yalis.android.helper;

import java.io.*;
import java.nio.ByteBuffer;
import java.nio.charset.*;
import java.security.MessageDigest;

/** Fixed, bounded local operations. No shell command or input-injection opcode. */
public final class ClipboardProtocol {
    public static final int MAGIC = 0x59434c50, LIMIT = 256 * 1024;
    public static final int PING = 1, READ = 2, WRITE = 3, FOCUS = 4, STOP = 5;
    private ClipboardProtocol() {}
    public static byte[] read(DataInputStream input, int limit) throws IOException {
        int size = input.readInt();
        if (size < 0 || size > limit) throw new IOException("Clipboard frame size limit");
        byte[] bytes = new byte[size]; input.readFully(bytes); return bytes;
    }
    public static void write(DataOutputStream output, byte[] bytes) throws IOException {
        if (bytes.length > LIMIT) throw new IOException("Clipboard size limit");
        output.writeInt(bytes.length); output.write(bytes); output.flush();
    }
    public static String text(byte[] bytes) throws CharacterCodingException {
        return StandardCharsets.UTF_8.newDecoder().onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT).decode(ByteBuffer.wrap(bytes)).toString();
    }
    public static byte[] bytes(CharSequence text) throws IOException {
        if (text.length() > LIMIT) throw new IOException("Clipboard size limit");
        ByteBuffer encoded = StandardCharsets.UTF_8.newEncoder().onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT).encode(java.nio.CharBuffer.wrap(text));
        if (encoded.remaining() > LIMIT) throw new IOException("Clipboard size limit");
        byte[] bytes = new byte[encoded.remaining()]; encoded.get(bytes); return bytes;
    }
    public static byte[] focusToken(String dump) throws Exception {
        String focused = null;
        for (String line : dump.split("\n")) {
            line = line.trim();
            if (!line.startsWith("mCurrentFocus=")) continue;
            if (focused != null || !line.startsWith("mCurrentFocus=Window{")) throw new IOException("Ambiguous or unavailable focus");
            focused = line;
        }
        if (focused == null) throw new IOException("Focused window unavailable");
        return MessageDigest.getInstance("SHA-256").digest(focused.getBytes(StandardCharsets.UTF_8));
    }
}
