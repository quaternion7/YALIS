package dev.yalis.android;

import android.content.Context;
import android.os.SystemClock;
import android.util.Base64;
import dev.yalis.android.helper.ClipboardProtocol;
import java.io.ByteArrayOutputStream;
import java.security.MessageDigest;
import java.util.ArrayDeque;
import java.util.Arrays;
import java.util.function.Consumer;
import org.json.*;

/** Explicit text transfers only. Host focus, local window and helper lifetime are frozen. */
final class ClipboardExchange implements AutoCloseable {
    private final ClipboardClient client;
    private final Consumer<String> log;
    private final ArrayDeque<JSONObject> controls = new ArrayDeque<>();
    private final ArrayDeque<Long> retired = new ArrayDeque<>();
    private JSONObject roster, outbound;
    private Receive receive;
    private Serve serve;
    private long earlyId, earlySince;
    private static final class Receive {
        long id, since, verifyAt;
        JSONObject scope;
        byte[] token;
        int size = -1;
        ByteArrayOutputStream bytes = new ByteArrayOutputStream();
        boolean ended, writeQueued, installed, checking, readySent;
    }
    private static final class Serve {
        long id, since;
        byte[] bytes;
        int offset;
        boolean header;
    }
    ClipboardExchange(Context context, Consumer<String> log) { this.log = log; client = new ClipboardClient(context, log); }
    boolean available() { return client.ready(); }
    private void retire(long id) { if (!retired.contains(id)) { retired.add(id); if (retired.size() > 16) retired.remove(); } }
    private void cancel(long id, boolean tellHost) throws JSONException {
        client.cancel(id); retire(id);
        if (receive != null && receive.id == id) receive = null;
        if (serve != null && serve.id == id) serve = null;
        // Keep an unacknowledged outbound frame intact until the mailbox accepts it.
        if (tellHost) controls.add(new JSONObject().put("kind", "clipboard_cancel").put("id", id));
    }
    void clear() {
        if (receive != null) client.cancel(receive.id);
        if (serve != null) client.cancel(serve.id);
        receive = null; serve = null; roster = null; outbound = null; controls.clear(); retired.clear(); earlyId = 0;
    }
    void roster(JSONObject next) throws JSONException {
        if (roster != null && !InteractionAgent.sameScope(roster.optJSONObject("scope"), next.optJSONObject("scope"))) {
            if (receive != null) cancel(receive.id, false);
            if (serve != null) cancel(serve.id, false);
        }
        roster = next;
    }
    private boolean focused(JSONObject scope) {
        return roster != null && InteractionAgent.sameScope(scope, roster.optJSONObject("scope"))
            && InteractionAgent.sameTarget(roster.optJSONObject("receiver"), roster.optJSONObject("focused"));
    }
    boolean control(JSONObject packet) throws JSONException {
        if (controls.size() >= 8) return false;
        String kind = packet.getString("kind"); long id;
        switch (kind) {
            case "clipboard_offer":
                id = packet.getLong("transfer"); JSONObject scope = packet.getJSONObject("scope");
                if (!focused(scope) || !available()) { cancel(id, true); return true; }
                if (receive != null && receive.id == id) return true;
                if (!client.offer(new ClipboardClient.Job(id, ClipboardProtocol.FOCUS, null, null))) return false;
                if (receive != null) cancel(receive.id, false);
                receive = new Receive(); receive.id = id; receive.scope = scope; receive.since = SystemClock.elapsedRealtime(); receive.checking = true;
                return true;
            case "clipboard_read":
                id = packet.getLong("id");
                if (serve != null && serve.id == id) return true;
                JSONArray formats = packet.getJSONArray("formats"); boolean text = false;
                for (int n = 0; n < formats.length(); n++) if ("text".equals(formats.getString(n))) text = true;
                if (!available() || !text || serve != null) {
                    if (outbound != null) return false;
                    outbound = new JSONObject().put("kind", "error").put("id", id); return true;
                }
                if (!client.offer(new ClipboardClient.Job(id, ClipboardProtocol.READ, null, null))) return false;
                serve = new Serve(); serve.id = id; serve.since = SystemClock.elapsedRealtime(); return true;
            case "clipboard_cancel": cancel(packet.getLong("id"), false); return true;
            case "clipboard_done":
                id = packet.getLong("id");
                if (receive != null && receive.id == id && receive.readySent && InteractionAgent.sameScope(receive.scope, packet.getJSONObject("scope"))) cancel(id, false);
                return true;
            default: return true;
        }
    }
    boolean data(JSONObject packet) throws JSONException {
        if (controls.size() >= 8) return false;
        long id = packet.getLong("id"); String kind = packet.getString("kind");
        if (retired.contains(id)) return true;
        if (receive == null) {
            if ("start".equals(kind)) {
                long now = SystemClock.elapsedRealtime(); if (earlyId != id) { earlyId = id; earlySince = now; }
                if (now - earlySince < 1000) return false;
            }
            cancel(id, true); return true;
        }
        if (receive.id != id) { retire(id); return true; }
        try {
            if ("start".equals(kind) && receive.size == -1 && "text".equals(packet.getString("format"))) {
                long size = packet.getLong("size"); if (size < 0 || size > ClipboardProtocol.LIMIT) throw new IllegalArgumentException();
                receive.size = (int)size;
            } else if ("chunk".equals(kind) && receive.size != -1 && !receive.ended) {
                byte[] bytes = Base64.decode(packet.getString("data"), Base64.NO_WRAP);
                if (packet.getLong("offset") != receive.bytes.size() || bytes.length > 16384 || bytes.length > receive.size - receive.bytes.size()) throw new IllegalArgumentException();
                receive.bytes.write(bytes, 0, bytes.length);
            } else if ("end".equals(kind) && !receive.ended && receive.size >= 0 && receive.size == receive.bytes.size()) receive.ended = true;
            else throw new IllegalArgumentException();
        } catch (IllegalArgumentException error) { cancel(id, true); }
        return true;
    }
    JSONObject control() { return controls.poll(); }
    JSONObject data() { return outbound; }
    void acceptedData() { outbound = null; }
    void tick() throws JSONException {
        long now = SystemClock.elapsedRealtime();
        if (controls.size() >= 8) return;
        if (receive != null && (!available() || !focused(receive.scope) || now - receive.since >= 20000)) cancel(receive.id, true);
        if (controls.size() < 8 && serve != null && (!available() || now - serve.since >= 20000)) cancel(serve.id, true);
        ClipboardClient.Result result;
        while (controls.size() < 8 && (result = client.result()) != null) {
            ClipboardClient.Job job = result.job();
            if (serve != null && serve.id == job.id() && job.operation() == ClipboardProtocol.READ) {
                if (result.success()) serve.bytes = result.bytes();
                else { cancel(serve.id, true); log.accept("Clipboard text unavailable; input connection retained"); }
            }
            if (receive == null || receive.id != job.id()) continue;
            if (!result.success()) { cancel(receive.id, true); log.accept("Clipboard operation cancelled; no paste authorized"); continue; }
            if (job.operation() == ClipboardProtocol.WRITE) { receive.installed = true; receive.verifyAt = 0; }
            else if (job.operation() == ClipboardProtocol.FOCUS) {
                receive.checking = false;
                if (receive.token == null) {
                    receive.token = result.bytes(); controls.add(new JSONObject().put("kind", "clipboard_accepted").put("id", receive.id).put("scope", receive.scope));
                } else if (!MessageDigest.isEqual(receive.token, result.bytes())) { cancel(receive.id, true); continue; }
                else if (receive.installed && !receive.readySent && NativeBridge.inputIdle()) {
                    controls.add(new JSONObject().put("kind", "clipboard_ready").put("id", receive.id).put("scope", receive.scope)); receive.readySent = true;
                }
                if (receive != null) receive.verifyAt = now + 200;
            }
        }
        if (receive != null && receive.token != null) {
            if (receive.ended && !receive.writeQueued && client.offer(new ClipboardClient.Job(receive.id, ClipboardProtocol.WRITE, receive.token, receive.bytes.toByteArray()))) receive.writeQueued = true;
            if (receive.installed && !receive.checking && now >= receive.verifyAt
                    && client.offer(new ClipboardClient.Job(receive.id, ClipboardProtocol.FOCUS, null, null))) receive.checking = true;
        }
        if (outbound == null && serve != null && serve.bytes != null) {
            if (!serve.header) { serve.header = true; outbound = new JSONObject().put("kind", "start").put("id", serve.id).put("format", "text").put("size", serve.bytes.length); }
            else if (serve.offset < serve.bytes.length) {
                int end = Math.min(serve.offset + 16384, serve.bytes.length);
                outbound = new JSONObject().put("kind", "chunk").put("id", serve.id).put("offset", serve.offset)
                    .put("data", Base64.encodeToString(Arrays.copyOfRange(serve.bytes, serve.offset, end), Base64.NO_WRAP)); serve.offset = end;
            } else { outbound = new JSONObject().put("kind", "end").put("id", serve.id); serve = null; }
        }
    }
    @Override public void close() { client.close(); clear(); }
}
