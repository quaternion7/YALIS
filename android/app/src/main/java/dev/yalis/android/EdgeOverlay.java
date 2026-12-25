package dev.yalis.android;

import android.content.Context;
import android.graphics.*;
import android.os.*;
import android.provider.Settings;
import android.view.*;
import android.app.KeyguardManager;
import org.json.*;
import java.util.*;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.atomic.AtomicReference;
import java.util.function.Consumer;

/** Optional, focus-scoped hover windows. Never injects input or blocks the backend. */
final class EdgeOverlay implements AutoCloseable {
    private static final class State {
        final JSONObject roster, scope;
        final List<EdgePolicy.Rule> rules;
        final Set<String> ready=new HashSet<>();
        final String scopeKey;
        final boolean focused, menu;
        State(JSONObject roster,List<EdgePolicy.Rule> rules,boolean menu) throws JSONException {
            this.roster=roster;this.rules=rules;this.menu=menu;
            scope=roster.getJSONObject("scope");
            scopeKey=scope.getJSONArray("run").toString()+":"+scope.getLong("revision")+":"+scope.getLong("selection");
            JSONObject receiver=roster.getJSONObject("receiver");
            focused=InteractionAgent.sameTarget(receiver,roster.optJSONObject("focused"));
            JSONArray entries=roster.getJSONArray("entries");
            for(int n=0;n<entries.length();n++) {
                JSONObject entry=entries.getJSONObject(n),target=entry.getJSONObject("target");
                if(entry.getBoolean("ready") && !InteractionAgent.sameTarget(receiver,target)) ready.add(EdgePreferences.target(target));
            }
        }
        boolean enabled() { for(EdgePolicy.Rule r:rules) if(r.enabled && ready.contains(r.target)) return true; return false; }
    }
    private final Context context;
    private final WindowManager windows;
    private final Consumer<String> log;
    private final Handler main=new Handler(Looper.getMainLooper());
    private final AtomicReference<State> state=new AtomicReference<>();
    private final ArrayBlockingQueue<JSONObject> replies=new ArrayBlockingQueue<>(16);
    private final View[] views=new View[8];
    private final EdgePolicy policy=new EdgePolicy(new java.security.SecureRandom()::nextLong);
    private volatile long heartbeat;
    private volatile boolean closed;
    private Rect bounds;
    private String installedScope="";
    private List<EdgePolicy.Rule> installedRules=Collections.emptyList();
    private Set<String> installedReady=Collections.emptySet();
    private long loggedRequest;
    private long permissionAt,geometryAt,retryAt;
    private boolean permitted,failed;

    EdgeOverlay(Context context,Consumer<String> log) {
        this.context=context.getApplicationContext();this.log=log;
        windows=context.getSystemService(WindowManager.class);main.post(pump);
    }
    void update(JSONObject roster,List<EdgePolicy.Rule> rules,boolean menu) throws JSONException {
        if(closed) return;
        State previous=state.get();
        boolean changed=roster==null ? previous!=null : previous==null || previous.roster!=roster || previous.rules!=rules || previous.menu!=menu;
        if(roster==null) state.set(null);
        else if(changed)
            state.set(new State(roster,rules,menu));
        heartbeat=SystemClock.uptimeMillis();
        if(changed) main.post(()->{if(!closed){main.removeCallbacks(pump);pump.run();}});
    }
    JSONObject reply() { return replies.poll(); }
    void reset() { state.set(null);replies.clear(); }
    private void hide() {
        installedScope="";policy.reset();
        for(int n=0;n<views.length;n++) if(views[n]!=null) {
            try { windows.removeViewImmediate(views[n]); } catch(RuntimeException ignored) { }
            views[n]=null;
        }
        bounds=null;replies.clear();loggedRequest=0;
    }
    private boolean available(long now) {
        if(now-permissionAt>=250 || permissionAt==0) {
            permitted=Settings.canDrawOverlays(context) && context.getSystemService(PowerManager.class).isInteractive()
                && !context.getSystemService(KeyguardManager.class).isKeyguardLocked();
            permissionAt=now;
        }
        return permitted;
    }
    private static Rect area(int zone,int width,int height) {
        switch(zone) {
            case 0:return new Rect(0,2,2,height-2);
            case 1:return new Rect(width-2,2,width,height-2);
            case 2:return new Rect(2,0,width-2,2);
            case 3:return new Rect(2,height-2,width-2,height);
            default:
                int x=(zone==5 || zone==7)?width-2:0,y=zone>=6?height-2:0;
                return new Rect(x,y,x+2,y+2);
        }
    }
    private void show(int zone) {
        Rect area=area(zone,bounds.width(),bounds.height());
        View view=new View(context);view.setBackgroundColor(Color.TRANSPARENT);
        view.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        view.setOnHoverListener((v,event)->{
            if(!event.isFromSource(InputDevice.SOURCE_MOUSE)) return false;
            try {
                policy.hover(zone,event.getActionMasked()!=MotionEvent.ACTION_HOVER_EXIT,event.getEventTime());
                evaluate(SystemClock.uptimeMillis());
            } catch(Exception|LinkageError error) { unavailable(error,SystemClock.uptimeMillis()); }
            return false;
        });
        WindowManager.LayoutParams p=new WindowManager.LayoutParams(area.width(),area.height(),
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE|WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL|WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN,
            PixelFormat.TRANSLUCENT);
        p.gravity=Gravity.TOP|Gravity.LEFT;p.x=area.left;p.y=area.top;p.alpha=.01f;
        p.setFitInsetsTypes(0);p.layoutInDisplayCutoutMode=WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
        p.setTitle("YALIS screen edge");windows.addView(view,p);views[zone]=view;
    }
    private void evaluate(long now) {
        State current=state.get();long nativeState=NativeBridge.edgeInput();int input=(int)nativeState&31;
        if(current==null || current.menu || !current.focused || (input&16)==0 || now-heartbeat>500) return;
        if(!installedScope.equals(current.scopeKey) || !installedRules.equals(current.rules) || !installedReady.equals(current.ready)) return;
        EdgePolicy.Request request=policy.tick(input&15,nativeState>>>8,now);
        if(request!=null && request.scope.equals(current.scopeKey)) try {
            JSONObject packet=new JSONObject().put("kind","select_device").put("id",request.id)
                .put("scope",current.scope).put("target",EdgePreferences.target(request.target));
            if(replies.offer(packet) && loggedRequest!=request.id) {
                log.accept("Edge selection requested; scoped local rule; input contents excluded");
                loggedRequest=request.id;
            }
        } catch(JSONException error) { throw new IllegalStateException("Edge request unavailable",error); }
    }
    private void unavailable(Throwable error,long now) {
        hide();retryAt=now+1000;
        if(!failed) log.accept("Edge observer unavailable; input retained: "+error.getClass().getSimpleName());
        failed=true;
    }
    private final Runnable pump=new Runnable() {
        @Override public void run() {
            if(closed) {hide();return;}
            long now=SystemClock.uptimeMillis();State current=state.get();
            try {
                long nativeState=NativeBridge.edgeInput();int input=(int)nativeState&31;
                if(now<retryAt || current==null || !current.focused || current.menu || !current.enabled()
                        || (input&16)==0 || now-heartbeat>500 || !available(now)) hide();
                else {
                    if(!installedScope.equals(current.scopeKey) || !installedRules.equals(current.rules)
                            || !installedReady.equals(current.ready)) hide();
                    if(bounds==null || now-geometryAt>=250) {
                        Rect next=windows.getMaximumWindowMetrics().getBounds();geometryAt=now;
                        if(bounds!=null && !bounds.equals(next)) hide();
                        bounds=next;
                    }
                    if(bounds.width()<6 || bounds.height()<6) throw new IllegalStateException("Display geometry unavailable");
                    if(installedScope.isEmpty()) policy.configure(current.scopeKey,current.rules,current.ready,input&15,nativeState>>>8,now);
                    installedScope=current.scopeKey;
                    installedRules=current.rules;installedReady=current.ready;
                    for(int n=0;n<8;n++) {
                        if(policy.wanted(n) && views[n]==null) show(n);
                        else if(!policy.wanted(n) && views[n]!=null) {windows.removeViewImmediate(views[n]);views[n]=null;policy.hover(n,false,now);}
                    }
                    evaluate(now);failed=false;
                }
            } catch(Exception|LinkageError error) {
                unavailable(error,now);
            }
            main.postDelayed(this,current!=null && current.focused && !current.menu && current.enabled()?16:250);
        }
    };
    @Override public void close() {closed=true;state.set(null);replies.clear();main.removeCallbacks(pump);main.post(this::hide);}
}
