package dev.yalis.android.helper;

/** Run secret codec; no token is persisted or logged. */
public final class GuardianToken {
    private GuardianToken() {}
    public static byte[] decode(String text) {
        if (!text.matches("[a-f0-9]{64}")) throw new IllegalArgumentException("Invalid run token");
        return UhidMain.hex(text);
    }
}
