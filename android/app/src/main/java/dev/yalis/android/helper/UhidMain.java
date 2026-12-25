package dev.yalis.android.helper;

import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.ByteArrayInputStream;

/** Child shell process owns all UHID FDs; its guardian is a different process. */
public final class UhidMain {
    // Standard HID descriptors: 256-key bitmap, 16-button/16-bit relative mouse,
    // and 32 simultaneous Consumer-page usages. Android owns layout and repeat.
    private static final byte[] KEYBOARD = hex("05010906a101050719002aff001500250175019600018102c0");
    private static final byte[] MOUSE = hex("05010902a1010901a10005091901291015002501750195108102050109300931093816018026ff7f751095038106050c0a380216018026ff7f751095018106c0c0");
    private static final byte[] CONSUMER = hex("050c0901a101150026ff0219002aff02751095208100c0");
    private static final int[] SIZES = {32, 10, 64};
    private static UhidDevice[] devices;
    // Keep the lock strongly reachable until actual process death, not merely
    // until an error path returns. A replacement cannot overlap a frozen owner.
    private static java.nio.channels.FileChannel ownerFile;
    private static java.nio.channels.FileLock ownerLock;
    static byte[] hex(String text) {
        byte[] data = new byte[text.length() / 2];
        for (int i = 0; i < data.length; i++) data[i] = (byte) Integer.parseInt(text.substring(i * 2, i * 2 + 2), 16);
        return data;
    }
    private static void open() throws Exception {
        if (devices != null) return;
        devices = new UhidDevice[3];
        devices[0] = new UhidDevice("YALIS Virtual Keyboard", KEYBOARD);
        devices[1] = new UhidDevice("YALIS Virtual Mouse", MOUSE);
        devices[2] = new UhidDevice("YALIS Consumer Controls", CONSUMER);
        release();
    }
    private static void release() throws Exception {
        if (devices != null) for (int i = 0; i < devices.length; i++) if (devices[i] != null) devices[i].report(new byte[SIZES[i]]);
    }
    private static void reports(byte[] packet) throws Exception {
        if (devices == null) throw new IllegalStateException("UHID devices not ready");
        // Validate the complete batch before the first native write.
        DataInputStream input = new DataInputStream(new ByteArrayInputStream(packet, 2, packet.length - 2));
        while (input.available() != 0) {
            int device = input.readUnsignedByte();
            int length = input.readUnsignedShort();
            if (device < 1 || device > 3 || length != SIZES[device - 1] || length > input.available())
                throw new IllegalArgumentException("Invalid UHID report batch");
            input.skipBytes(length);
        }
        input = new DataInputStream(new ByteArrayInputStream(packet, 2, packet.length - 2));
        while (input.available() != 0) {
            int device = input.readUnsignedByte();
            byte[] data = new byte[input.readUnsignedShort()];
            input.readFully(data);
            devices[device - 1].report(data);
        }
    }
    public static void main(String[] args) {
        try {
            if (android.os.Process.myUid() != 2000 || args.length != 1 || !args[0].matches("[0-9]{5,7}")) throw new SecurityException("Shell helper only");
            String lockPath = "/data/local/tmp/yalis-input-" + args[0] + ".lock";
            ownerFile = new java.io.FileOutputStream(lockPath, true).getChannel();
            android.system.Os.chmod(lockPath, 0600);
            ownerLock = ownerFile.tryLock();
            if (ownerLock == null) throw new IllegalStateException("Previous YALIS input owner still exists");
            DataInputStream input = new DataInputStream(System.in);
            DataOutputStream output = new DataOutputStream(System.out);
            while (true) {
                byte[] packet = HelperProtocol.read(input);
                switch (packet[0]) {
                    case HelperProtocol.OPEN: open(); break;
                    case HelperProtocol.REPORTS: reports(packet); break;
                    case HelperProtocol.RELEASE: release(); break;
                    case HelperProtocol.PING: break;
                    case HelperProtocol.STOP: release(); return;
                    default: throw new IllegalArgumentException("Helper command");
                }
                output.writeByte(0);
                output.flush();
            }
        } catch (Exception error) {
            android.util.Log.e("YALIS.Helper", "UHID owner stopped", error);
        } finally {
            if (devices != null) for (UhidDevice device : devices) if (device != null) try { device.close(); } catch (Exception ignored) {}
        }
    }
}
