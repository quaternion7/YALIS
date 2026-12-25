package dev.yalis.android.helper;

import android.system.Os;
import android.system.OsConstants;
import java.io.FileDescriptor;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.charset.StandardCharsets;

/**
 * UHID CREATE2/INPUT2 framing adapted from Genymobile scrcpy 5.0.1 UhidManager.
 * Copyright (C) Genymobile. Apache-2.0; see android/THIRD_PARTY.md.
 * No display association or hidden Android API is used for the default screen.
 */
final class UhidDevice implements AutoCloseable {
    private FileDescriptor fd;
    UhidDevice(String name, byte[] descriptor) throws Exception {
        fd = Os.open("/dev/uhid", OsConstants.O_RDWR | OsConstants.O_CLOEXEC, 0);
        try { write(createPacket(name, descriptor)); awaitConsumer(); }
        catch (Exception error) { close(); throw error; }
    }
    static byte[] createPacket(String name, byte[] descriptor) {
        if (descriptor.length == 0 || descriptor.length > 4096) throw new IllegalArgumentException("HID descriptor size");
        ByteBuffer buffer = ByteBuffer.allocate(280 + descriptor.length).order(ByteOrder.nativeOrder());
        buffer.putInt(11);
        byte[] bytes = name.getBytes(StandardCharsets.UTF_8);
        buffer.put(bytes, 0, Math.min(bytes.length, 127));
        buffer.position(260);
        buffer.putShort((short) descriptor.length).putShort((short) 6);
        buffer.putInt(0).putInt(0).putInt(0).putInt(0).put(descriptor);
        return buffer.array();
    }
    static byte[] inputPacket(byte[] data) {
        if (data.length == 0 || data.length > 4096) throw new IllegalArgumentException("HID report size");
        return ByteBuffer.allocate(6 + data.length).order(ByteOrder.nativeOrder())
            .putInt(12).putShort((short) data.length).put(data).array();
    }
    void report(byte[] data) throws Exception { write(inputPacket(data)); }
    private void awaitConsumer() throws Exception {
        // CREATE2 returning only proves registration. Wait for Android's input
        // reader to open the device before a network Ready can authorize input.
        long deadline = android.os.SystemClock.elapsedRealtime() + 500;
        byte[] event = new byte[4380];
        android.system.StructPollfd poll = new android.system.StructPollfd();
        poll.fd = fd; poll.events = (short) OsConstants.POLLIN;
        while (android.os.SystemClock.elapsedRealtime() < deadline) {
            int remaining = (int) Math.max(1, deadline - android.os.SystemClock.elapsedRealtime());
            if (Os.poll(new android.system.StructPollfd[]{poll}, remaining) == 0) continue;
            if ((poll.revents & OsConstants.POLLIN) == 0) throw new IOException("UHID readiness channel closed");
            int length = Os.read(fd, event, 0, event.length);
            if (length >= 4 && ByteBuffer.wrap(event).order(ByteOrder.nativeOrder()).getInt() == 4) return;
        }
        throw new IOException("Android input reader did not open UHID device");
    }
    private void write(byte[] packet) throws Exception {
        // A partial UHID event must never be completed with a second write.
        if (Os.write(fd, packet, 0, packet.length) != packet.length) throw new IOException("Partial UHID write");
    }
    @Override public void close() throws Exception {
        FileDescriptor previous = fd;
        fd = null;
        if (previous != null) Os.close(previous);
    }
}
