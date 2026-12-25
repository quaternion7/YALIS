package dev.yalis.android;

import android.content.Context;
import java.util.ArrayDeque;
import java.util.function.Consumer;
import org.json.*;

/** Optional UI mailbox consumer. No input injection or clipboard polling. */
final class InteractionAgent implements AutoCloseable {
    private final Context context;
    private final Consumer<String> log;
    private final DeviceOverlay overlay;
    private final ClipboardExchange clipboard;
    private final EdgeOverlay edges;
    private java.util.List<EdgePolicy.Rule> edgeRules=java.util.Collections.emptyList();
    private String encodedEdges;
    private boolean invalidEdges;
    private final Thread worker;
    private final ArrayDeque<JSONObject> outgoing = new ArrayDeque<>();
    private volatile boolean stopped;
    private long generation, ackControl, ackData, sequenceControl = 1, sequenceData = 1;
    private JSONObject roster;
    private boolean failed;
    private long edgeRequest;

    InteractionAgent(Context context, Consumer<String> log) {
        this.context = context.getApplicationContext(); this.log = log;
        overlay = new DeviceOverlay(this.context);
        clipboard = new ClipboardExchange(this.context, log);
        edges = new EdgeOverlay(this.context, log);
        worker = new Thread(this::run, "yalis-interactions"); worker.setDaemon(true); worker.start();
    }
    static boolean sameTarget(JSONObject a, JSONObject b) {
        return a != null && b != null && a.optString("kind").equals(b.optString("kind")) && a.optString("id").equals(b.optString("id"));
    }
    static boolean sameScope(JSONObject a, JSONObject b) {
        if (a == null || b == null || a.optLong("revision", -1) != b.optLong("revision", -2) || a.optLong("selection", -1) != b.optLong("selection", -2)) return false;
        JSONArray x = a.optJSONArray("run"), y = b.optJSONArray("run");
        if (x == null || y == null || x.length() != 16 || y.length() != 16) return false;
        for (int n = 0; n < 16; n++) if (x.optInt(n, -1) != y.optInt(n, -2)) return false;
        return true;
    }
    private JSONObject capabilities() throws JSONException {
        android.content.SharedPreferences preferences = ConnectionService.settings(context);
        int key = preferences.getInt("pasteKey", 0x45), modifiers = preferences.getInt("pasteModifiers", 1);
        if (key < 1 || key > 0xdf || modifiers < 0 || modifiers > 15 || (key == 0x19 && modifiers == 1)) { key = 0x45; modifiers = 1; }
        return new JSONObject().put("selector", overlay.available()).put("text", clipboard.available()).put("png", false)
            .put("paste_shortcut", new JSONObject().put("key", key).put("modifiers", modifiers))
            .put("edges",new JSONObject().put("enabled",EdgePreferences.enabled(preferences)).put("shortcut",JSONObject.NULL));
    }
    private void clear() { edgeRequest=0;roster = null; ConnectionService.deviceRoster = ""; outgoing.clear(); ackControl = 0; ackData = 0; overlay.reset(); clipboard.clear(); edges.reset(); }
    private boolean control(JSONObject packet) throws JSONException {
        String kind = packet.getString("kind");
        if("set_edges".equals(kind)){
            long id=packet.getLong("id");
            if(id>edgeRequest){
                edgeRequest=id;
                if(!EdgePreferences.setEnabled(ConnectionService.settings(context),packet.getBoolean("enabled")))log.accept("Edge toggle preference could not be saved; input retained");
                else log.accept("Edge switching enabled="+packet.getBoolean("enabled"));
                edges.reset();outgoing.removeIf(p->"select_device".equals(p.optString("kind")));
            }
            outgoing.add(new JSONObject().put("kind","edges_applied").put("id",id).put("enabled",EdgePreferences.enabled(ConnectionService.settings(context))));return true;
        }
        if ("roster".equals(kind)) {
            JSONObject next = packet.getJSONObject("roster");
            if (roster != null && !sameScope(roster.optJSONObject("scope"), next.optJSONObject("scope"))) overlay.reset();
            roster = next; ConnectionService.deviceRoster = next.toString(); clipboard.roster(next); return true;
        }
        if ("menu".equals(kind)) {
            JSONObject scope = packet.getJSONObject("scope");
            if (roster == null || !sameScope(roster.optJSONObject("scope"), scope)
                    || !sameTarget(roster.optJSONObject("receiver"), roster.optJSONObject("focused"))) {
                outgoing.add(new JSONObject().put("kind", "menu_cancelled").put("id", packet.getLong("id")).put("scope", scope));
                return true;
            }
            return overlay.offer(packet);
        }
        return clipboard.control(packet);
    }

    private void step() throws JSONException {
        JSONObject poll = new JSONObject().put("generation", generation).put("ack_control", ackControl).put("ack_data", ackData)
            .put("sequence_control", sequenceControl).put("sequence_data", sequenceData).put("control", outgoing.isEmpty() ? JSONObject.NULL : outgoing.peek())
            .put("data", clipboard.data() == null ? JSONObject.NULL : clipboard.data()).put("capabilities", capabilities());
        JSONObject response = new JSONObject(NativeBridge.interactions(poll.toString()));
        if (response.has("error")) throw new IllegalStateException("Optional UI control unavailable");
        long next = response.getLong("generation");
        if (next != generation) { clear(); generation = next; sequenceControl = response.getLong("accepted_control") + 1; sequenceData = response.getLong("accepted_data") + 1; }
        else if (!outgoing.isEmpty() && response.getLong("accepted_control") == sequenceControl) { outgoing.remove(); sequenceControl++; }
        if (next == generation && clipboard.data() != null && response.getLong("accepted_data") == sequenceData) { clipboard.acceptedData(); sequenceData++; }
        if (generation == 0) { edges.reset(); return; }
        JSONArray incoming = response.optJSONArray("control");
        if (incoming != null && incoming.getLong(0) > ackControl && outgoing.size() < 16 && control(incoming.getJSONObject(1))) ackControl = incoming.getLong(0);
        JSONArray data = response.optJSONArray("data");
        if (data != null && data.getLong(0) > ackData && clipboard.data(data.getJSONObject(1))) ackData = data.getLong(0);
        clipboard.tick();
        while (outgoing.size() < 16) {
            JSONObject action = clipboard.control(); if (action == null) break;
            outgoing.add(action);
        }
        while (outgoing.size() < 16) {
            JSONObject reply = overlay.reply(); if (reply == null) break;
            if (roster != null && sameScope(reply.optJSONObject("scope"), roster.optJSONObject("scope"))) outgoing.add(reply);
        }
        try {
            android.content.SharedPreferences saved=ConnectionService.settings(context);
            String encoded=saved.getString(EdgePreferences.KEY,"[]");
            if(!java.util.Objects.equals(encoded,encodedEdges)) {
                encodedEdges=encoded;edgeRules=EdgePreferences.load(saved);invalidEdges=false;
            }
            boolean enabled=EdgePreferences.enabled(saved);
            if(!enabled)outgoing.removeIf(p->"select_device".equals(p.optString("kind")));
            edges.update(enabled?roster:null,edgeRules,overlay.visible());
            while(outgoing.size()<16) {
                JSONObject action=edges.reply();if(action==null)break;
                if(roster!=null && sameScope(action.optJSONObject("scope"),roster.optJSONObject("scope"))
                        && sameTarget(roster.optJSONObject("receiver"),roster.optJSONObject("focused"))) outgoing.add(action);
            }
        } catch(Exception error) {
            edgeRules=java.util.Collections.emptyList();edges.reset();
            if(!invalidEdges)log.accept("Screen edge rules unavailable; input and selector retained");
            invalidEdges=true;
        }
    }
    private void run() {
        while (!stopped) {
            try { step(); if (failed && roster != null) ConnectionService.deviceRoster = roster.toString(); failed = false; Thread.sleep(generation == 0 ? 100 : 16); }
            catch (InterruptedException ignored) { return; }
            catch (Exception error) {
                if (!failed) log.accept("Optional device selector unavailable; input connection retained");
                failed = true; ConnectionService.deviceRoster = ""; overlay.reset(); edges.reset();
                try { Thread.sleep(250); } catch (InterruptedException ignored) { return; }
            }
        }
    }
    @Override public void close() { stopped = true; worker.interrupt(); ConnectionService.deviceRoster = ""; overlay.close(); clipboard.close(); edges.close(); }
}
