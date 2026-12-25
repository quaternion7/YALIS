package dev.yalis.edgeproof;

import android.app.Activity;
import android.content.*;
import android.content.res.Configuration;
import android.graphics.*;
import android.net.Uri;
import android.os.*;
import android.provider.Settings;
import android.util.Log;
import android.view.*;
import android.widget.*;
import org.json.JSONObject;
import java.util.concurrent.atomic.AtomicInteger;

/** Bounded hover-only experiment. No network, recording or input-injection APIs. */
public final class EdgeProofActivity extends Activity {
    private static final String[] EDGES = {"Left", "Right", "Top", "Bottom", "Top-left", "Top-right", "Bottom-left", "Bottom-right"};
    private final Handler main = new Handler(Looper.getMainLooper());
    private final AtomicInteger generation = new AtomicInteger();
    private WindowManager windows;
    private View surface;
    private TextView status;
    private Spinner selection;
    private CheckBox ctrl;
    private boolean hit;
    private int hits, records;
    private void record(String event, JSONObject detail) {
        if (records++ >= 64) return;
        try { detail.put("event", event).put("elapsed_ms", SystemClock.elapsedRealtime()); Log.i("YALIS.EdgeProof", detail.toString()); }
        catch (Exception ignored) { /* Diagnostics cannot retain the window. */ }
    }
    private void stop(String reason) {
        generation.incrementAndGet();
        if (surface != null) {
            try { windows.removeViewImmediate(surface); } catch (RuntimeException ignored) { }
            surface = null; record("stopped", new JSONObject());
        }
        if (status != null) status.setText(reason + " · Hits: " + hits);
    }
    private void start() {
        if (!Settings.canDrawOverlays(this)) { status.setText("Allow display over other apps first."); return; }
        stop("Starting"); hit=false; hits=0; records=0;
        int run=generation.incrementAndGet(), edge=selection.getSelectedItemPosition();
        boolean requireCtrl=ctrl.isChecked();
        Rect screen=windows.getCurrentWindowMetrics().getBounds();
        int band=2, width=edge<2 ? band : edge<4 ? screen.width() : band;
        int height=edge<2 ? screen.height() : band;
        int x=(edge==1 || edge==5 || edge==7) ? screen.width()-width : 0;
        int y=(edge==3 || edge>=6) ? screen.height()-height : 0;
        View view=new View(this); view.setBackgroundColor(Color.BLUE);
        view.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        view.setOnHoverListener((v,event)->{
            if (!event.isFromSource(InputDevice.SOURCE_MOUSE)) return false;
            if (event.getActionMasked()==MotionEvent.ACTION_HOVER_EXIT) { hit=false; return false; }
            if (!hit && (!requireCtrl || (event.getMetaState() & KeyEvent.META_CTRL_MASK) != 0)) {
                hit=true; hits++;
                try { record("edge_hit",new JSONObject().put("edge",EDGES[edge]).put("ctrl",(event.getMetaState() & KeyEvent.META_CTRL_MASK) != 0)
                    .put("x",event.getRawX()).put("y",event.getRawY()).put("mouse_source",true)); }
                catch (Exception ignored) { }
                status.setText("Detected " + EDGES[edge] + " · Hits: " + hits);
            }
            return false;
        });
        WindowManager.LayoutParams params=new WindowManager.LayoutParams(width,height,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE|WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL|WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN,
            PixelFormat.TRANSLUCENT);
        params.gravity=Gravity.TOP|Gravity.LEFT;params.x=x;params.y=y;params.alpha=.01f;
        params.setFitInsetsTypes(0);params.layoutInDisplayCutoutMode=WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
        params.setTitle("YALIS temporary edge proof");
        try {
            windows.addView(view,params);surface=view;
            view.post(()->{int[] location=new int[2];view.getLocationOnScreen(location);
                try {record("geometry",new JSONObject().put("edge",EDGES[edge]).put("x",location[0]).put("y",location[1]).put("width",view.getWidth()).put("height",view.getHeight()));}
                catch(Exception ignored) { }});
            status.setText("Observing for 60 seconds. Hold Ctrl, then move to the edge. Does not switch.");
            main.postDelayed(()->{if(generation.get()==run)stop("Observation complete");},60000);
            Thread deadline=new Thread(()->{try{Thread.sleep(65000);}catch(InterruptedException ignored){}
                if(generation.get()==run)android.os.Process.killProcess(android.os.Process.myPid());},"edge-proof-deadline");
            deadline.setDaemon(true);deadline.start();
        } catch(RuntimeException error) {stop("Window unavailable: "+error.getClass().getSimpleName());}
    }
    @Override public void onCreate(Bundle saved) {
        super.onCreate(saved);windows=getSystemService(WindowManager.class);
        LinearLayout box=new LinearLayout(this);box.setOrientation(LinearLayout.VERTICAL);box.setPadding(36,32,36,24);setContentView(box);
        TextView title=new TextView(this);title.setText("YALIS Edge Proof");title.setTextSize(24);box.addView(title);
        TextView text=new TextView(this);text.setText("Temporary detection test. A 2-pixel edge window receives mouse hover; clicks/touches inside that strip may be consumed. Use the middle of an edge first. System bars may obscure corners. No automatic switch or input injection.");box.addView(text);
        selection=new Spinner(this);selection.setAdapter(new ArrayAdapter<>(this,android.R.layout.simple_spinner_dropdown_item,EDGES));box.addView(selection);
        ctrl=new CheckBox(this);ctrl.setText("Require Ctrl held at arrival");ctrl.setChecked(true);box.addView(ctrl);
        Button permission=new Button(this);permission.setText("Allow display over other apps");permission.setOnClickListener(v->startActivity(new Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION,Uri.parse("package:"+getPackageName()))));box.addView(permission);
        Button start=new Button(this);start.setText("Start 60-second observer");start.setOnClickListener(v->start());box.addView(start);
        Button end=new Button(this);end.setText("Stop observer");end.setOnClickListener(v->stop("Stopped"));box.addView(end);
        status=new TextView(this);status.setText("Stopped");box.addView(status);
        // Explicit proof-only launch: no synthetic screen taps or Home key.
        if (getIntent().getBooleanExtra("observe", false)) main.post(()->{start();moveTaskToBack(true);});
    }
    @Override public void onConfigurationChanged(Configuration next) {super.onConfigurationChanged(next);stop("Rotation changed; start again for the new geometry");}
    @Override public void onDestroy() {stop("Activity closed");super.onDestroy();}
}
