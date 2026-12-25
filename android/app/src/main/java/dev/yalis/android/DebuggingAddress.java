package dev.yalis.android;

import java.net.InetAddress;
import java.util.regex.Pattern;

/** Explicit local-device debugging endpoint; never an arbitrary remote command target. */
final class DebuggingAddress {
    final String host;
    final int port;
    private DebuggingAddress(String host, int port) { this.host = host; this.port = port; }

    static DebuggingAddress parse(String text) {
        String[] parts = text.trim().split(":", -1);
        if (parts.length != 2 || !Pattern.matches("[0-9.]+", parts[0]))
            throw new IllegalArgumentException("Use the phone's IPv4 address and port from Wireless debugging.");
        String[] octets = parts[0].split("\\.", -1);
        if (octets.length != 4) throw new IllegalArgumentException("Invalid IPv4 address.");
        for (String octet : octets) {
            if (octet.isEmpty() || octet.length() > 3 || Integer.parseInt(octet) > 255)
                throw new IllegalArgumentException("Invalid IPv4 address.");
        }
        int port = Integer.parseInt(parts[1]);
        if (port < 1 || port > 65535) throw new IllegalArgumentException("Invalid debugging port.");
        return new DebuggingAddress(parts[0], port);
    }

    void requireLocalDevice() throws Exception {
        InetAddress address = InetAddress.getByName(host);
        if (address.isAnyLocalAddress() || (!address.isLoopbackAddress()
                && java.net.NetworkInterface.getByInetAddress(address) == null))
            throw new IllegalArgumentException("Debugging activation must target this phone's own address.");
    }
}
