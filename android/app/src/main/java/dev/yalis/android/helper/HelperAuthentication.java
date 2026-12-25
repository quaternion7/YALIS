package dev.yalis.android.helper;

import java.io.DataInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.MessageDigest;
import java.security.SecureRandom;
import javax.crypto.Mac;
import javax.crypto.spec.SecretKeySpec;

/** Mutual local authentication with JCA HMAC; the run secret is never sent. */
public final class HelperAuthentication {
    private static final SecureRandom RANDOM = new SecureRandom();
    private HelperAuthentication() {}

    static byte[] proof(String role, byte[] secret, byte[] appNonce, byte[] helperNonce) throws GeneralSecurityException {
        Mac mac = Mac.getInstance("HmacSHA256");
        mac.init(new SecretKeySpec(secret, "HmacSHA256"));
        mac.update(("YALIS local " + role + " v1\0").getBytes(StandardCharsets.US_ASCII));
        mac.update(appNonce); mac.update(helperNonce);
        return mac.doFinal();
    }
    private static byte[] nonce() {
        byte[] value = new byte[32]; RANDOM.nextBytes(value); return value;
    }
    private static byte[] read(InputStream input) throws IOException {
        byte[] value = new byte[32]; new DataInputStream(input).readFully(value); return value;
    }
    public static void app(InputStream input, OutputStream output, String token) throws Exception {
        byte[] secret = GuardianToken.decode(token), appNonce = nonce();
        output.write(appNonce); output.flush();
        byte[] helperNonce = read(input), received = read(input);
        if (!MessageDigest.isEqual(received, proof("helper", secret, appNonce, helperNonce)))
            throw new SecurityException("Local helper authentication failed");
        output.write(proof("app", secret, appNonce, helperNonce)); output.flush();
    }
    public static void helper(InputStream input, OutputStream output, String token) throws Exception {
        byte[] secret = GuardianToken.decode(token), appNonce = read(input), helperNonce = nonce();
        output.write(helperNonce); output.write(proof("helper", secret, appNonce, helperNonce)); output.flush();
        if (!MessageDigest.isEqual(read(input), proof("app", secret, appNonce, helperNonce)))
            throw new SecurityException("Local app authentication failed");
    }
}
