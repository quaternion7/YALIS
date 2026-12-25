package dev.yalis.android;

import android.app.KeyguardManager;
import android.content.Context;
import android.graphics.Color;
import android.graphics.PixelFormat;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.os.SystemClock;
import android.provider.Settings;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.WindowManager;
import android.widget.*;
import java.util.ArrayList;
import java.util.concurrent.ArrayBlockingQueue;
import org.json.*;

/** No-focus selector. Its lifetime and mailbox are independent of native input. */
final class DeviceOverlay implements AutoCloseable {
    private final Context context;
    private final WindowManager windows;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final ArrayBlockingQueue<JSONObject> commands = new ArrayBlockingQueue<>(16);
    private final ArrayBlockingQueue<JSONObject> replies = new ArrayBlockingQueue<>(16);
    private final ArrayList<TextView> rows = new ArrayList<>();
    private volatile boolean closed;
    private volatile long heartbeat;
    private volatile long checked;
    private volatile boolean permitted;
    private volatile boolean showing;
    private FrameLayout root;
    private ScrollView scroll;
    private JSONObject scope;
    private JSONArray entries;
    private long id, lastId;
    private String lastRun = "";
    private int selected = -1, hovered = -1;
    private boolean ready, clipboard;

    DeviceOverlay(Context context) {
        this.context = context.getApplicationContext();
        windows = context.getSystemService(WindowManager.class);
        main.post(pump);
    }
    private int dp(int value) { return Math.round(value * context.getResources().getDisplayMetrics().density); }
    boolean available() {
        long now = SystemClock.uptimeMillis();
        if (closed || now - heartbeat >= 2000) return false;
        // Polling the local mailbox must not become 125 Binder calls/second
        // while ordinary input is active and no selector is visible.
        if (now - checked >= 250) {
            permitted = Settings.canDrawOverlays(context)
                && context.getSystemService(PowerManager.class).isInteractive()
                && !context.getSystemService(KeyguardManager.class).isKeyguardLocked();
            checked = now;
        }
        return permitted;
    }
    boolean offer(JSONObject command) { return !closed && commands.offer(command); }
    boolean visible() { return showing; }
    JSONObject reply() { return replies.poll(); }
    void reset() {
        commands.clear(); replies.clear();
        commands.offer(new JSONObject());
    }
    private final Runnable pump = new Runnable() {
        @Override public void run() {
            if (closed) { hide(); return; }
            heartbeat = SystemClock.uptimeMillis();
            try {
                JSONObject command;
                while ((command = commands.poll()) != null) {
                    if (!command.has("id")) { hide(); lastId = 0; lastRun = ""; }
                    else handle(command);
                }
                if (root != null && !available()) cancel();
            } catch (Exception error) { cancel(); }
            main.postDelayed(this, 16);
        }
    };
    private void respond(String kind, JSONObject target) {
        if (scope == null) return;
        try {
            JSONObject response = new JSONObject().put("kind", kind).put("id", id).put("scope", scope);
            if (target != null) response.put("target", target);
            if (!replies.offer(response)) { closed = true; hide(); }
        } catch (JSONException ignored) { closed = true; hide(); }
    }
    private void hide() {
        showing=false;
        if (root != null) {
            try { windows.removeViewImmediate(root); } catch (RuntimeException ignored) { /* Already removed by the window manager. */ }
        }
        root = null; entries = null; scope = null; rows.clear(); selected = -1; hovered = -1; ready = false;
    }
    private void cancel() { respond("menu_cancelled", null); hide(); }
    private void choose(int index) throws JSONException {
        if (entries != null && index >= 0 && index < entries.length() && entries.getJSONObject(index).getBoolean("ready")) {
            respond("menu_selected", entries.getJSONObject(index).getJSONObject("target")); hide();
        } else cancel();
    }
    private void highlight(int index) {
        if (entries == null || index < 0 || index >= entries.length() || !entries.optJSONObject(index).optBoolean("ready")) return;
        selected = index;
        for (int n = 0; n < rows.size(); n++) rows.get(n).setBackgroundColor(n == selected ? Color.rgb(35, 69, 99) : Color.TRANSPARENT);
        TextView row = rows.get(index);
        scroll.requestChildFocus(row, row);
    }
    private void handle(JSONObject packet) throws Exception {
        long request = packet.getLong("id"); JSONObject requestedScope = packet.getJSONObject("scope");
        JSONObject action = packet.getJSONObject("action"); String operation = action.getString("action");
        String run = requestedScope.getJSONArray("run").toString();
        if ("close".equals(operation)) {
            if (request == id && InteractionAgent.sameScope(scope, requestedScope)) hide();
            if (!run.equals(lastRun) || request > lastId) { lastRun = run; lastId = request; }
            return;
        }
        if ("open".equals(operation)) {
            if (run.equals(lastRun) && request <= lastId) return;
            cancel(); lastRun = run; lastId = request;
            id = request; scope = requestedScope;
            checked = 0; // Fresh permission/screen check before creating a window.
            if (!available()) { cancel(); return; }
            clipboard = "clipboard_sources".equals(action.getString("kind"));
            entries = action.getJSONObject("roster").getJSONArray("entries");
            if (entries.length() == 0 || entries.length() > 17) { cancel(); return; }
            show(action); return;
        }
        if (root == null || request != id || !InteractionAgent.sameScope(scope, requestedScope)) return;
        if ("confirm".equals(operation)) choose(selected);
        else if ("pointer_confirm".equals(operation)) choose(hovered);
        else if ("step".equals(operation)) {
            boolean reverse = action.getBoolean("reverse");
            for (int n = 1; n <= entries.length(); n++) {
                int index = Math.floorMod(selected + (reverse ? -n : n), entries.length());
                if (entries.getJSONObject(index).getBoolean("ready")) { highlight(index); break; }
            }
        }
    }
    private TextView text(String value, int size) {
        TextView text = new TextView(context); text.setText(value); text.setTextSize(size); text.setTextColor(Color.rgb(230, 235, 240));
        text.setPadding(dp(10), dp(8), dp(10), dp(8)); return text;
    }
    private void show(JSONObject action) throws Exception {
        FrameLayout surface = new FrameLayout(context);
        LinearLayout card = new LinearLayout(context); card.setOrientation(LinearLayout.VERTICAL); card.setBackgroundColor(Color.rgb(17, 24, 32));
        card.setPadding(dp(8), dp(4), dp(8), dp(4));
        card.addView(text(clipboard ? "Paste clipboard from" : "Switch device", 18));
        scroll = new ScrollView(context); LinearLayout list = new LinearLayout(context); list.setOrientation(LinearLayout.VERTICAL); scroll.addView(list);
        JSONObject focused = action.getJSONObject("roster").optJSONObject("focused"), requested = action.optJSONObject("selected");
        int initial = -1;
        for (int n = 0; n < entries.length(); n++) {
            JSONObject entry = entries.getJSONObject(n); boolean enabled = entry.getBoolean("ready");
            String status = InteractionAgent.sameTarget(focused, entry.getJSONObject("target")) ? " · Current" : enabled ? "" : " · Unavailable";
            TextView row = text((n < 9 ? (n + 1) + "   " : "     ") + entry.getString("label") + status, 16);
            row.setAlpha(enabled ? 1f : .45f); row.setFocusable(false); row.setEnabled(enabled);
            final int index = n;
            row.setOnHoverListener((view, event) -> {
                if (event.getActionMasked() == MotionEvent.ACTION_HOVER_EXIT) { if (hovered == index) hovered = -1; }
                else { hovered = index; highlight(index); }
                return true;
            });
            row.setOnClickListener(view -> { try { choose(index); } catch (JSONException ignored) { cancel(); } });
            rows.add(row); list.addView(row);
            if (enabled && (initial == -1 || InteractionAgent.sameTarget(requested, entry.getJSONObject("target")))) initial = n;
        }
        int height = context.getResources().getDisplayMetrics().heightPixels;
        card.addView(scroll, new LinearLayout.LayoutParams(-1, Math.min(dp(entries.length() * 42), height * 2 / 3)));
        TextView hint = text("Enter or click to choose · 1-9 · Esc cancels", 12); hint.setTextColor(Color.rgb(163, 175, 188)); card.addView(hint);
        FrameLayout.LayoutParams layout = new FrameLayout.LayoutParams(Math.min(dp(380), context.getResources().getDisplayMetrics().widthPixels - dp(24)), -2, Gravity.CENTER);
        surface.addView(card, layout);
        surface.setOnClickListener(view -> cancel());
        card.setOnClickListener(view -> { /* Keep taps within the card local to the selector. */ });
        WindowManager.LayoutParams window = new WindowManager.LayoutParams(-1, -1, WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN, PixelFormat.TRANSLUCENT);
        window.setTitle("YALIS device selector");
        root = surface; windows.addView(surface, window); showing=true; highlight(initial);
        surface.post(() -> { if (root == surface && !ready) { ready = true; respond("menu_ready", null); } });
    }
    @Override public void close() { closed = true; commands.clear(); main.post(this::hide); }
}
