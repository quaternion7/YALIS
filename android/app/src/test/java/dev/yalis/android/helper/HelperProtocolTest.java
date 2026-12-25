package dev.yalis.android.helper;
import java.io.*;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import org.junit.Test;
import static org.junit.Assert.*;

public class HelperProtocolTest {
    private static byte[] framed(byte[] packet) throws Exception {
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        HelperProtocol.write(new DataOutputStream(bytes), packet); return bytes.toByteArray();
    }
    @Test public void rejectsTruncatedOversizedAndUnknownCommands() throws Exception {
        for (byte[] bytes : new byte[][]{new byte[]{0,0,0,1,4}, new byte[]{0,1,0,0}, framed(new byte[]{99,0}), framed(new byte[]{4,0,0}), new byte[]{0,0,0,2,4}}) {
            assertThrows(IOException.class, () -> HelperProtocol.read(new DataInputStream(new ByteArrayInputStream(bytes))));
        }
        assertArrayEquals(new byte[]{4,1}, HelperProtocol.read(new DataInputStream(new ByteArrayInputStream(framed(new byte[]{4,1})))));
    }
    @Test public void encodesKernelAbiFieldsAtPackedOffsets() {
        byte[] packet = UhidDevice.createPacket("YALIS", new byte[]{5,1});
        ByteBuffer buffer = ByteBuffer.wrap(packet).order(ByteOrder.nativeOrder());
        assertEquals(11, buffer.getInt(0)); assertEquals(2, buffer.getShort(260));
        assertEquals(6, buffer.getShort(262)); assertEquals(282, packet.length);
        assertArrayEquals(new byte[]{5,1}, java.util.Arrays.copyOfRange(packet,280,282));
        byte[] report = UhidDevice.inputPacket(new byte[]{16,32,48});
        buffer = ByteBuffer.wrap(report).order(ByteOrder.nativeOrder());
        assertEquals(12, buffer.getInt(0)); assertEquals(3, buffer.getShort(4)); assertEquals(9, report.length);
    }
}
