package dev.yalis.android.helper;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;

/** Private inherited/local socket protocol, separate from the YALIS network protocol. */
public final class HelperProtocol {
    public static final int MAX_PACKET = 16384;
    public static final int OPEN = 1, REPORTS = 2, RELEASE = 3, PING = 4, STOP = 5;
    private HelperProtocol() {}
    public static byte[] read(DataInputStream input) throws IOException {
        int size = input.readInt();
        if (size < 2 || size > MAX_PACKET) throw new IOException("Helper packet length limit");
        byte[] data = new byte[size];
        input.readFully(data);
        if (data[0] < OPEN || data[0] > STOP || (data[1] != 0 && data[1] != 1))
            throw new IOException("Invalid helper command");
        if (data[0] != REPORTS && (size != 2 || data[1] != 0 && data[0] != PING))
            throw new IOException("Unexpected helper payload");
        return data;
    }
    public static void write(DataOutputStream output, byte[] data) throws IOException {
        output.writeInt(data.length);
        output.write(data);
        output.flush();
    }
}
