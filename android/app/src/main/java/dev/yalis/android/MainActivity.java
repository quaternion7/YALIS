package dev.yalis.android;

import android.Manifest;
import android.app.Activity;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Intent;
import android.content.SharedPreferences;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.text.InputType;
import android.view.View;
import android.widget.*;
import java.util.concurrent.Executors;

public final class MainActivity extends Activity {
    private final Handler handler = new Handler(Looper.getMainLooper());
    private final java.util.concurrent.ExecutorService background = Executors.newSingleThreadExecutor();
    private TextView status;
    private LinearLayout devices;
    private String shownRoster = "";
    private EditText host, certificate, debugging;
    private CheckBox multi,edgesEnabled;
    private CheckBox sendAudio, receiveAudio;
    private Button audioTarget;
    private TextView audioStatus,microphoneVolumeLabel;
    private SeekBar microphoneVolume;
    private String audioPreferenceKey = "";
    private Button start, pair;
    private String transientStatus;
    private boolean pendingPairing;
    private final Runnable refresh = new Runnable() {
        @Override public void run() {
            String text = ConnectionService.state;
            if (!ConnectionService.running && PairingService.status != null) text = PairingService.status;
            if (ConnectionService.running) {
                String nativeStatus = NativeBridge.status();
                if (nativeStatus != null && !nativeStatus.isEmpty()) text = nativeStatus;
            }
            status.setText(transientStatus == null ? text : transientStatus);
            showDevices();
            if(edgesEnabled!=null){boolean enabled=EdgePreferences.enabled(ConnectionService.settings(MainActivity.this));if(edgesEnabled.isChecked()!=enabled)edgesEnabled.setChecked(enabled);}
            if (sendAudio != null) {
                String key = AudioAgent.preferenceKey(MainActivity.this);
                if (!key.equals(audioPreferenceKey)) { audioPreferenceKey=key; sendAudio.setChecked(ConnectionService.settings(MainActivity.this).getBoolean(key,false)); receiveAudio.setChecked(ConnectionService.settings(MainActivity.this).getBoolean(AudioAgent.receiveKey(MainActivity.this),false)); microphoneVolume.setProgress(AudioAgent.receiveLevel(MainActivity.this)); }
                audioStatus.setText(AudioAgent.state);
                audioTarget.setText("Microphone app: "+audioTargetLabel());
            }
            start.setText(ConnectionService.running ? "Stop" : "Start");
            for (View view : new View[]{host, certificate, debugging, multi, pair}) view.setEnabled(!ConnectionService.running);
            pair.setText(PairingService.running ? "Cancel pairing" : "Pair this phone");
            start.setEnabled(!PairingService.running);
            handler.postDelayed(this, 500);
        }
    };
    private String audioTargetLabel(){
        String name=AudioAgent.targetPackage(this);
        if (name.isEmpty()) return "Choose app";
        try{return getPackageManager().getApplicationLabel(getPackageManager().getApplicationInfo(name,0)).toString();}
        catch(Exception ignored){return "Choose app";}
    }
    private void chooseAudioTarget(){
        android.content.pm.PackageManager manager=getPackageManager();
        java.util.TreeMap<String,String> packages=new java.util.TreeMap<>();
        Intent launcher=new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER);
        for(android.content.pm.ResolveInfo activity:manager.queryIntentActivities(launcher,0)){
            android.content.pm.ApplicationInfo app=activity.activityInfo.applicationInfo;
            if(app.uid>=10000&&app.uid/100000==android.os.Process.myUid()/100000&&app.uid!=android.os.Process.myUid())packages.put(app.packageName,activity.loadLabel(manager).toString());
        }
        java.util.ArrayList<String> ids=new java.util.ArrayList<>(packages.keySet());
        ids.sort((a,b)->packages.get(a).compareToIgnoreCase(packages.get(b)));
        String[] labels=new String[ids.size()];for(int i=0;i<labels.length;i++)labels[i]=packages.get(ids.get(i));
        String selected=AudioAgent.targetPackage(this);
        new android.app.AlertDialog.Builder(this).setTitle("Host microphone target")
            .setSingleChoiceItems(labels,ids.indexOf(selected),(dialog,index)->{
                ConnectionService.settings(this).edit().putString(AudioAgent.targetKey(this),ids.get(index)).apply();
                audioTarget.setText("Microphone app: "+audioTargetLabel());dialog.dismiss();
            }).setNegativeButton("Cancel",null).show();
    }
    private int dp(int n) { return Math.round(n * getResources().getDisplayMetrics().density); }
    private TextView label(LinearLayout parent, String text, int size) {
        TextView view = new TextView(this); view.setText(text); view.setTextSize(size);
        view.setPadding(0, dp(10), 0, dp(4)); parent.addView(view); return view;
    }
    private EditText field(LinearLayout parent, String hint, String initial, boolean multiline) {
        EditText view = new EditText(this); view.setHint(hint); view.setText(initial); view.setTextSize(14);
        view.setInputType(InputType.TYPE_CLASS_TEXT | (multiline ? InputType.TYPE_TEXT_FLAG_MULTI_LINE : InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD));
        if (multiline) { view.setMinLines(2); view.setMaxLines(5); } else view.setSingleLine(true);
        parent.addView(view, new LinearLayout.LayoutParams(-1, -2)); return view;
    }
    private Button button(LinearLayout parent, String text, View.OnClickListener action) {
        Button view = new Button(this); view.setText(text); view.setAllCaps(false); view.setOnClickListener(action); parent.addView(view); return view;
    }
    @Override public void onCreate(Bundle saved) {
        super.onCreate(saved);
        SharedPreferences settings = ConnectionService.settings(this);
        ScrollView scroll = new ScrollView(this);
        LinearLayout content = new LinearLayout(this); content.setOrientation(LinearLayout.VERTICAL);
        content.setPadding(dp(20), dp(12), dp(20), dp(20)); scroll.addView(content); setContentView(scroll);
        label(content, "YALIS", 28);
        label(content, "LAN keyboard and mouse", 14);
        status = label(content, "Stopped", 17);
        start = button(content, "Start", v -> {
            transientStatus = null;
            PairingService.status = null;
            if (ConnectionService.running) startService(new Intent(this, ConnectionService.class).setAction("stop"));
            else {
                settings.edit().putString("host", host.getText().toString().trim()).putString("certificate", certificate.getText().toString().trim())
                    .putString("debuggingAddress", debugging.getText().toString().trim()).putBoolean("multi", multi.isChecked()).apply();
                if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != android.content.pm.PackageManager.PERMISSION_GRANTED)
                    requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, 1);
                startForegroundService(new Intent(this, ConnectionService.class));
            }
        });
        edgesEnabled=new CheckBox(this);edgesEnabled.setText("Edge switching on this phone");edgesEnabled.setChecked(EdgePreferences.enabled(settings));
        edgesEnabled.setOnCheckedChangeListener((button,enabled)->{if(enabled!=EdgePreferences.enabled(settings))EdgePreferences.setEnabled(settings,enabled);});content.addView(edgesEnabled);
        label(content, "Devices · Host order", 18);
        devices = new LinearLayout(this); devices.setOrientation(LinearLayout.VERTICAL); content.addView(devices);
        label(content, "Trusted host", 18);
        host = field(content, "Host address:port", settings.getString("host", ""), false);
        certificate = field(content, "Host public certificate (PEM)", settings.getString("certificate", ""), true);
        multi = new CheckBox(this); multi.setText(dev.yalis.android.R.string.multi_device_host); multi.setChecked(settings.getBoolean("multi", true)); content.addView(multi);
        button(content, "Copy this phone's public certificate", v -> background.execute(() -> {
            try {
                String own = NativeBridge.identity(getFilesDir().getAbsolutePath());
                handler.post(() -> { getSystemService(ClipboardManager.class).setPrimaryClip(ClipData.newPlainText("YALIS phone certificate", own)); transientStatus = "Public certificate copied"; });
            } catch (Exception error) { handler.post(() -> transientStatus = "Identity unavailable"); }
        }));
        CheckBox keepAwake = new CheckBox(this);
        keepAwake.setText(dev.yalis.android.R.string.keep_screen_awake);
        keepAwake.setChecked(settings.getBoolean("keepScreenAwake", false));
        keepAwake.setEnabled(ScreenAwake.available(this));
        keepAwake.setOnCheckedChangeListener((button, enabled) -> settings.edit().putBoolean("keepScreenAwake", enabled).apply());
        content.addView(keepAwake);
        label(content, "Includes standby. Allow display over other apps for background screen hold. Power button still locks normally.", 13);
        label(content, "Audio · Host", 18);
        sendAudio = new CheckBox(this);sendAudio.setText("Send this phone's audio to Host");
        audioPreferenceKey=AudioAgent.preferenceKey(this);sendAudio.setChecked(settings.getBoolean(audioPreferenceKey,false));
        sendAudio.setOnCheckedChangeListener((button,enabled) -> settings.edit().putBoolean(audioPreferenceKey,enabled).apply());content.addView(sendAudio);
        audioStatus=label(content,AudioAgent.state,14);
        label(content,"Phone output requires Host receive consent; local playback is redirected while sharing.",13);
        receiveAudio=new CheckBox(this);receiveAudio.setText("Use Host microphone in selected app");
        receiveAudio.setChecked(settings.getBoolean(AudioAgent.receiveKey(this),false));
        receiveAudio.setOnCheckedChangeListener((button,enabled)->settings.edit().putBoolean(AudioAgent.receiveKey(this),enabled).apply());content.addView(receiveAudio);
        microphoneVolumeLabel=label(content,"Host microphone volume · "+AudioAgent.receiveLevel(this)+"%",14);
        microphoneVolume=new SeekBar(this);microphoneVolume.setMax(100);microphoneVolume.setProgress(AudioAgent.receiveLevel(this));content.addView(microphoneVolume);
        microphoneVolume.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener(){
            @Override public void onProgressChanged(SeekBar bar,int level,boolean user){
                microphoneVolumeLabel.setText("Host microphone volume · "+level+"%");
                if(user)ConnectionService.settings(MainActivity.this).edit().putInt(AudioAgent.levelKey(MainActivity.this),level).apply();
            }
            @Override public void onStartTrackingTouch(SeekBar bar){}
            @Override public void onStopTrackingTouch(SeekBar bar){}
        });
        audioTarget=button(content,"Microphone app: "+audioTargetLabel(),view->chooseAudioTarget());
        label(content,"Experimental app-specific microphone routing, not a Bluetooth device. Start recording after connecting. Calls and individual apps need verification.",13);
        clipboardShortcut(content, settings);
        label(content, "Device selector", 18);
        label(content, "Allow display over other apps to show the switch selector on this phone. It never takes keyboard focus.", 13);
        button(content, "Display over other apps", v -> {
            try { startActivity(new Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, android.net.Uri.parse("package:" + getPackageName()))); }
            catch (RuntimeException error) { transientStatus = "Open Android app settings to allow display over other apps for YALIS."; }
        });
        label(content, "Wireless debugging activation", 18);
        label(content, "Tap Pair this phone, open Wireless debugging, then Pair device with pairing code. Keep that dialog open and enter the code through YALIS's notification reply.", 14);
        button(content, "Open Developer options", v -> startActivity(new Intent(Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS)));
        debugging = field(content, "Debugging address:port (optional override)", settings.getString("debuggingAddress", ""), false);
        pair = button(content, "Pair this phone", v -> {
            transientStatus = null;
            if (PairingService.running) startService(new Intent(this, PairingService.class).setAction(PairingService.CANCEL));
            else if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != android.content.pm.PackageManager.PERMISSION_GRANTED) {
                pendingPairing = true;
                requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, 2);
            } else beginPairing();
        });
        label(content, "Closing this window keeps an active connection running. Use Stop to release YALIS input devices.", 13);
        if(settings.getBoolean("resumeAfterUpdate",false)&&!ConnectionService.running){
            try{startForegroundService(new Intent(this,ConnectionService.class));}
            catch(RuntimeException error){transientStatus="Connection resume unavailable; tap Start to retry.";}
        }
    }
    private void beginPairing() {
        startForegroundService(new Intent(this, PairingService.class).setAction(PairingService.START));
        startActivity(new Intent(Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS));
    }
    private void clipboardShortcut(LinearLayout content, SharedPreferences settings) {
        label(content, "Peer clipboard shortcut", 18);
        java.util.ArrayList<String> names = new java.util.ArrayList<>();
        java.util.ArrayList<Integer> usages = new java.util.ArrayList<>();
        for (int n = 1; n <= 24; n++) { names.add("F" + n); usages.add(n <= 12 ? 0x39 + n : 0x5b + n); }
        for (int n = 0; n < 26; n++) { names.add(Character.toString((char)('A' + n))); usages.add(4 + n); }
        for (int n = 1; n <= 9; n++) { names.add(Integer.toString(n)); usages.add(0x1d + n); } names.add("0"); usages.add(0x27);
        Spinner key = new Spinner(this); key.setAdapter(new ArrayAdapter<>(this, android.R.layout.simple_spinner_dropdown_item, names));
        content.addView(key); key.setSelection(Math.max(0, usages.indexOf(settings.getInt("pasteKey", 0x45))));
        LinearLayout modifiers = new LinearLayout(this); modifiers.setOrientation(LinearLayout.HORIZONTAL); content.addView(modifiers);
        CheckBox[] boxes = new CheckBox[4]; String[] labels = {"Ctrl", "Shift", "Alt", "Super"}; boolean[] updating = {false};
        for (int n = 0; n < 4; n++) { boxes[n] = new CheckBox(this); boxes[n].setText(labels[n]); boxes[n].setChecked((settings.getInt("pasteModifiers", 1) & (1 << n)) != 0); modifiers.addView(boxes[n]); }
        Runnable save = () -> {
            if (updating[0]) return;
            int code = usages.get(key.getSelectedItemPosition()), mask = 0;
            for (int n = 0; n < 4; n++) if (boxes[n].isChecked()) mask |= 1 << n;
            if (code == 0x19 && mask == 1) {
                transientStatus = "Ctrl+V is reserved for the paste action. Choose another shortcut.";
                updating[0] = true; key.setSelection(Math.max(0, usages.indexOf(settings.getInt("pasteKey", 0x45))));
                for (int n = 0; n < 4; n++) boxes[n].setChecked((settings.getInt("pasteModifiers", 1) & (1 << n)) != 0);
                updating[0] = false; return;
            }
            settings.edit().putInt("pasteKey", code).putInt("pasteModifiers", mask).apply();
        };
        for (CheckBox box : boxes) box.setOnCheckedChangeListener((button, checked) -> save.run());
        key.setOnItemSelectedListener(new AdapterView.OnItemSelectedListener() {
            @Override public void onItemSelected(AdapterView<?> parent, View view, int position, long id) { save.run(); }
            @Override public void onNothingSelected(AdapterView<?> parent) {}
        });
        label(content, "Text only on this phone. Use a different chord from the host's switch shortcut.", 13);
    }
    private void showDevices() {
        String current = ConnectionService.deviceRoster;
        if (current.equals(shownRoster) && devices.getChildCount() != 0) return;
        shownRoster = current; devices.removeAllViews();
        try {
            org.json.JSONObject roster = new org.json.JSONObject(current);
            org.json.JSONArray entries = roster.getJSONArray("entries");
            for (int n = 0; n < entries.length(); n++) {
                org.json.JSONObject entry = entries.getJSONObject(n), target = entry.getJSONObject("target");
                boolean here = InteractionAgent.sameTarget(target, roster.optJSONObject("receiver"));
                boolean focus = InteractionAgent.sameTarget(target, roster.optJSONObject("focused"));
                TextView row = label(devices, (n + 1) + ". " + entry.getString("label") + (here ? " · This phone" : "")
                    + (focus ? " · Input here" : entry.getBoolean("ready") ? " · Standby" : " · Unavailable"), 14);
                if (focus) row.setTextColor(android.graphics.Color.rgb(64,196,112));
                if (!here) {
                    final String identity=EdgePreferences.target(target);
                    EdgePolicy.Rule rule=EdgePreferences.get(EdgePreferences.load(ConnectionService.settings(this)),identity);
                    button(devices,rule.enabled ? "Screen edge: "+EdgePolicy.LABELS[rule.edge] : "Screen edge: Off",
                        v->editEdge(identity,entry.optString("label","Device")));
                }
            }
            label(devices, "Edge rules apply only to this phone. Tiny edge strips receive pointer events while enabled; system bars may cover corners.", 12);
        } catch (org.json.JSONException|IllegalArgumentException ignored) { label(devices, "Connect to receive the shared device order. Invalid local edge rules remain disabled.", 14); }
    }
    private void editEdge(String target,String name) {
        SharedPreferences saved=ConnectionService.settings(this);
        final EdgePolicy.Rule rule;
        try { rule=EdgePreferences.get(EdgePreferences.load(saved),target); }
        catch (org.json.JSONException|IllegalArgumentException error) { transientStatus="Local edge rules unavailable";return; }
        LinearLayout box=new LinearLayout(this);box.setOrientation(LinearLayout.VERTICAL);box.setPadding(dp(20),dp(8),dp(20),dp(8));
        CheckBox enabled=new CheckBox(this);enabled.setText("Switch to this device at a screen edge");enabled.setChecked(rule.enabled);box.addView(enabled);
        Spinner edge=new Spinner(this);edge.setAdapter(new ArrayAdapter<>(this,android.R.layout.simple_spinner_dropdown_item,EdgePolicy.LABELS));edge.setSelection(rule.edge);box.addView(edge);
        Spinner key=new Spinner(this);key.setAdapter(new ArrayAdapter<>(this,android.R.layout.simple_spinner_dropdown_item,EdgePolicy.KEY_LABELS));key.setSelection(rule.modifier);box.addView(key);
        CheckBox held=new CheckBox(this);held.setText("Allow the key to be held before reaching the edge");held.setChecked(rule.held);held.setEnabled(rule.modifier!=0);box.addView(held);
        key.setOnItemSelectedListener(new AdapterView.OnItemSelectedListener() {
            @Override public void onItemSelected(AdapterView<?> parent,View view,int position,long id) {held.setEnabled(position!=0);}
            @Override public void onNothingSelected(AdapterView<?> parent) { }
        });
        label(box,"Otherwise, reach the edge first and press the key. Move away from the edge after a focus change to rearm it.",12);
        android.app.AlertDialog dialog=new android.app.AlertDialog.Builder(this).setTitle("Switch to "+name)
            .setView(box).setNegativeButton("Cancel",null).setPositiveButton("Save",null).create();
        dialog.setOnShowListener(ignored->dialog.getButton(android.app.AlertDialog.BUTTON_POSITIVE).setOnClickListener(v->{
            try {
                EdgePreferences.save(saved,new EdgePolicy.Rule(target,enabled.isChecked(),edge.getSelectedItemPosition(),key.getSelectedItemPosition(),held.isChecked()));
                shownRoster="";dialog.dismiss();
            } catch(org.json.JSONException|IllegalArgumentException error) {Toast.makeText(this,error.getMessage(),Toast.LENGTH_LONG).show();}
        }));
        dialog.show();
    }
    @Override public void onRequestPermissionsResult(int request, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(request, permissions, results);
        if (request == 2 && pendingPairing) {
            pendingPairing = false;
            if (results.length != 0 && results[0] == android.content.pm.PackageManager.PERMISSION_GRANTED) beginPairing();
            else transientStatus = "Allow YALIS notifications to enter the pairing code without closing Android's dialog.";
        }
    }
    @Override protected void onResume() { super.onResume(); handler.post(refresh); }
    @Override protected void onPause() { handler.removeCallbacks(refresh); super.onPause(); }
    @Override protected void onDestroy() { background.shutdown(); super.onDestroy(); }
}
