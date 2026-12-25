package dev.yalis.android;

import android.content.Context;
import android.os.Build;
import android.util.AtomicFile;
import android.util.Base64;
import io.github.muntashirakon.adb.AbsAdbConnectionManager;
import io.github.muntashirakon.adb.AdbStream;
import io.github.muntashirakon.adb.AdbConnection;
import io.github.muntashirakon.adb.android.AdbMdns;
import org.bouncycastle.asn1.x500.X500Name;
import org.bouncycastle.cert.jcajce.JcaX509CertificateConverter;
import org.bouncycastle.cert.jcajce.JcaX509v3CertificateBuilder;
import org.bouncycastle.operator.jcajce.JcaContentSignerBuilder;
import org.bouncycastle.jce.provider.BouncyCastleProvider;
import org.conscrypt.Conscrypt;
import org.json.JSONObject;
import java.io.File;
import java.io.FileOutputStream;
import java.math.BigInteger;
import java.nio.charset.StandardCharsets;
import java.security.KeyFactory;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.PrivateKey;
import java.security.SecureRandom;
import java.security.Security;
import java.security.cert.Certificate;
import java.security.cert.CertificateFactory;
import java.security.spec.PKCS8EncodedKeySpec;
import java.util.Date;
import java.util.concurrent.TimeUnit;

/** Uses upstream LibADB for ADB/TLS/SPAKE2; no custom ADB or crypto protocol. */
final class AdbActivation extends AbsAdbConnectionManager {
    private final PrivateKey key;
    private final Certificate certificate;
    AdbActivation(Context context) throws Exception {
        synchronized (AdbActivation.class) {
            Security.insertProviderAt(Conscrypt.newProvider(), 1);
            setApi(Build.VERSION.SDK_INT);
            setTimeout(8, TimeUnit.SECONDS);
            setThrowOnUnauthorised(true);
            AtomicFile file = new AtomicFile(new File(context.getFilesDir(), "debugging-identity.json"));
            if (file.getBaseFile().exists()) {
                JSONObject saved = new JSONObject(new String(file.readFully(), StandardCharsets.UTF_8));
                key = KeyFactory.getInstance("RSA").generatePrivate(new PKCS8EncodedKeySpec(Base64.decode(saved.getString("key"), Base64.NO_WRAP)));
                certificate = CertificateFactory.getInstance("X.509").generateCertificate(
                    new java.io.ByteArrayInputStream(Base64.decode(saved.getString("certificate"), Base64.NO_WRAP)));
            } else {
                KeyPairGenerator generator = KeyPairGenerator.getInstance("RSA");
                generator.initialize(2048);
                KeyPair pair = generator.generateKeyPair();
                key = pair.getPrivate();
                X500Name name = new X500Name("CN=YALIS local debugging");
                long now = System.currentTimeMillis();
                certificate = new JcaX509CertificateConverter().setProvider(new BouncyCastleProvider()).getCertificate(
                    new JcaX509v3CertificateBuilder(name, new BigInteger(128, new SecureRandom()),
                        new Date(now - 86400000L), new Date(now + 315360000000L), name, pair.getPublic())
                        .build(new JcaContentSignerBuilder("SHA256withRSA").setProvider(new BouncyCastleProvider()).build(key)));
                JSONObject saved = new JSONObject().put("key", Base64.encodeToString(key.getEncoded(), Base64.NO_WRAP))
                    .put("certificate", Base64.encodeToString(certificate.getEncoded(), Base64.NO_WRAP));
                FileOutputStream output = file.startWrite();
                try { output.write((saved + "\n").getBytes(StandardCharsets.UTF_8)); file.finishWrite(output); }
                catch (Exception error) { file.failWrite(output); throw error; }
            }
        }
    }
    @Override protected PrivateKey getPrivateKey() { return key; }
    @Override protected Certificate getCertificate() { return certificate; }
    @Override protected String getDeviceName() { return "YALIS"; }

    void pairLocal(String endpoint, String code) throws Exception {
        DebuggingAddress address = DebuggingAddress.parse(endpoint);
        address.requireLocalDevice();
        if (!code.matches("[0-9]{6}")) throw new IllegalArgumentException("Enter the six-digit pairing code.");
        if (!pair(address.host, address.port, code)) throw new java.io.IOException("Pairing was not accepted.");
    }

    AdbStream activate(Context context, String endpoint, int helperPort, String token) throws Exception {
        return activate(context, endpoint, helperPort, token, "guardian");
    }
    AdbStream activateClipboard(Context context, String endpoint, int helperPort, String token) throws Exception {
        return activate(context, endpoint, helperPort, token, "clipboard");
    }
    AdbStream activateAudio(Context context, String endpoint, int helperPort, String token) throws Exception {
        return activate(context, endpoint, helperPort, token, "audio");
    }
    private AdbStream activate(Context context, String endpoint, int helperPort, String token, String role) throws Exception {
        boolean connected = false;
        if (!endpoint.trim().isEmpty()) {
            DebuggingAddress address = DebuggingAddress.parse(endpoint);
            address.requireLocalDevice();
            try { connected = connect(address.host, address.port); }
            catch (java.io.IOException error) { disconnect(); }
        }
        if (!connected) {
            // Reuse upstream mDNS, then independently enforce same-device scope.
            java.util.concurrent.CountDownLatch ready = new java.util.concurrent.CountDownLatch(1);
            java.util.concurrent.atomic.AtomicReference<String> found = new java.util.concurrent.atomic.AtomicReference<>();
            AdbMdns discovery = new AdbMdns(context, AdbMdns.SERVICE_TYPE_TLS_CONNECT, (host, port) -> {
                if (!(host instanceof java.net.Inet4Address) || port < 1) return;
                try {
                    String value = host.getHostAddress() + ":" + port;
                    DebuggingAddress.parse(value).requireLocalDevice();
                    if (found.compareAndSet(null, value)) ready.countDown();
                } catch (Exception ignored) { /* Ignore remote debugging daemons. */ }
            });
            discovery.start();
            try { if (!ready.await(6, TimeUnit.SECONDS)) throw new java.io.IOException("Enable Wireless debugging, or enter its current address and port."); }
            finally { discovery.stop(); }
            DebuggingAddress address = DebuggingAddress.parse(found.get());
            address.requireLocalDevice();
            connected = connect(address.host, address.port);
        }
        if (!connected) throw new java.io.IOException("Wireless debugging is unavailable.");
        // Only generated run identifiers and our installed APK path enter this fixed command.
        if (helperPort < 1 || helperPort > 65535 || !token.matches("[a-f0-9]{64}"))
            throw new IllegalArgumentException("Invalid helper run identity.");
        String apk = context.getApplicationInfo().sourceDir;
        if (apk.indexOf('\'') >= 0) throw new IllegalArgumentException("Unexpected APK path.");
        String helper;
        switch(role) {case "guardian":helper="GuardianMain";break;case "clipboard":helper="ClipboardMain";break;case "audio":helper="AudioMain";break;default:throw new IllegalArgumentException("Helper role rejected");}
        android.util.Log.i("YALIS", "Local debugging connected; launching " + role);
        // Keep a separate shell parent alive through authentication. ADB can
        // kill its immediate shell child even after setsid(); the guardian
        // must be a detached grandchild. nohup also handles the shell's HUP.
        // wait prevents early shell exit before the guardian detaches/connects.
        return openLauncher("shell:CLASSPATH='" + apk + "' /system/bin/nohup /system/bin/app_process /system/bin --nice-name=dev.yalis.android:" + role + " dev.yalis.android.helper." + helper + " " + helperPort + " " + android.os.Process.myUid() + " " + token + " </dev/null >/dev/null 2>&1 & wait");
    }

    private AdbStream openLauncher(String destination) throws Exception {
        AdbConnection connection = getAdbConnection();
        if (connection == null) throw new java.io.IOException("Local debugging disconnected.");
        java.util.concurrent.atomic.AtomicBoolean done = new java.util.concurrent.atomic.AtomicBoolean();
        Thread deadline = new Thread(() -> {
            try {
                Thread.sleep(8000);
                if (!done.get()) connection.close();
            } catch (Exception ignored) { /* The opening owner reports the error. */ }
        }, "yalis-launch-deadline");
        deadline.setDaemon(true); deadline.start();
        // LibADB's manager timeout covers connect, not openStream. Use its
        // existing connection directly so timeout/Stop can close it without
        // waiting on the manager's lock around a blocking stream open.
        try { return connection.open(destination); }
        finally { done.set(true); deadline.interrupt(); }
    }
}
