package dev.yalis.android;

import java.util.*;
import java.util.function.LongSupplier;

/** Local edge gestures. Selection authority and duplicate handling stay on Host. */
final class EdgePolicy {
    static final String[] EDGES = {"left", "right", "top", "bottom", "top_left", "top_right", "bottom_left", "bottom_right"};
    static final String[] LABELS = {"Left edge", "Right edge", "Top edge", "Bottom edge", "Top-left corner", "Top-right corner", "Bottom-left corner", "Bottom-right corner"};
    static final String[] MODIFIERS = {"none", "ctrl", "shift", "alt", "super"};
    static final String[] KEY_LABELS = {"No key", "Ctrl", "Shift", "Alt", "Super"};
    // Give the window manager time to report a cursor already inside a newly
    // focused strip. Such a cursor must leave before it can switch back.
    static final long FOCUS_GUARD_MS = 100;
    static final class Rule {
        final String target;
        final boolean enabled, held;
        final int edge, modifier;
        Rule(String target, boolean enabled, int edge, int modifier, boolean held) {
            if (!validTarget(target) || edge < 0 || edge >= 8 || modifier < 0 || modifier >= 5)
                throw new IllegalArgumentException("Invalid screen edge rule");
            this.target=target; this.enabled=enabled; this.edge=edge; this.modifier=modifier; this.held=held;
        }
        @Override public boolean equals(Object other) {
            if (!(other instanceof Rule)) return false;
            Rule r=(Rule)other;
            return target.equals(r.target) && enabled==r.enabled && edge==r.edge && modifier==r.modifier && held==r.held;
        }
        @Override public int hashCode() { return Objects.hash(target, enabled, edge, modifier, held); }
    }
    static final class Request {
        final long id;
        final String scope, target;
        final Rule rule;
        final int zone;
        final long until;
        long next;
        Request(long id, String scope, Rule rule, int zone, long now) {
            this.id=id; this.scope=scope; this.target=rule.target; this.rule=rule; this.zone=zone;
            until=now+1000; next=now;
        }
    }
    static boolean validTarget(String target) {
        return target != null && (target.equals("host") || (target.matches("[0-9a-f]{32}") && !target.equals("00000000000000000000000000000000")));
    }
    static void validate(List<Rule> rules) {
        if (rules.size()>17) throw new IllegalArgumentException("Too many screen edge rules");
        Set<String> targets=new HashSet<>(), chords=new HashSet<>();
        for (Rule r:rules) {
            if (!targets.add(r.target)) throw new IllegalArgumentException("Duplicate screen edge target");
            if (r.enabled && !chords.add(r.edge+":"+r.modifier))
                throw new IllegalArgumentException("Choose a distinct edge/key combination for each device");
        }
    }
    // The eight non-overlapping windows share corners with adjacent whole-edge
    // rules. A corner rule wins; no stacked windows can hide another rule.
    static boolean matches(int edge, int zone) {
        if (edge==zone) return true;
        if (zone<4 || edge>=4) return false;
        return (edge==0 && (zone==4 || zone==6)) || (edge==1 && (zone==5 || zone==7))
            || (edge==2 && (zone==4 || zone==5)) || (edge==3 && (zone==6 || zone==7));
    }
    private final LongSupplier ids;
    private final boolean[] inside=new boolean[8], armed=new boolean[8];
    private List<Rule> rules=Collections.emptyList();
    private Set<String> ready=Collections.emptySet();
    private String scope="";
    private long entered;
    private int previous;
    private long pressCounters;
    private boolean active, initialized;
    private Request pending;
    EdgePolicy(LongSupplier ids) { this.ids=ids; }
    void reset() {
        active=false; initialized=false; pending=null; previous=0; scope="";
        Arrays.fill(inside,false); Arrays.fill(armed,false);
    }
    void configure(String scope, List<Rule> rules, Set<String> ready, int modifiers, long counters, long now) {
        validate(rules);
        if (!active || !this.scope.equals(scope) || !this.rules.equals(rules) || !this.ready.equals(ready)) {
            reset(); active=true; this.scope=scope; this.rules=new ArrayList<>(rules);
            entered=now; previous=modifiers;pressCounters=counters;
        }
        this.ready=new HashSet<>(ready);
    }
    boolean wanted(int zone) {
        for (Rule r:rules) if (r.enabled && ready.contains(r.target) && matches(r.edge,zone)) return true;
        return false;
    }
    void hover(int zone, boolean present, long eventTime) {
        if (!active || zone<0 || zone>=8) return;
        inside[zone]=present;
        if (!present) armed[zone]=true;
        else if (eventTime<=entered) armed[zone]=false;
    }
    Request tick(int modifiers, long counters, long now) {
        if (!active) return null;
        if (!initialized && now-entered>=FOCUS_GUARD_MS) {
            initialized=true;
            for (int zone=0;zone<8;zone++) armed[zone]=!inside[zone];
        }
        int pressed=modifiers & ~previous;
        for(int bit=0;bit<4;bit++) if(((counters >>> (bit*12)) & 4095)!=((pressCounters >>> (bit*12)) & 4095)) pressed|=1<<bit;
        pressCounters=counters;
        previous=modifiers;
        if (pending!=null && (now>=pending.until || !ready.contains(pending.target)
                || !inside[pending.zone] || (pending.rule.held && pending.rule.modifier!=0
                && (modifiers & (1 << (pending.rule.modifier-1)))==0))) pending=null;
        if (pending==null && initialized) {
            Rule candidate=null; int selectedZone=-1;
            for (Rule r:rules) {
                if (!r.enabled || !ready.contains(r.target)) continue;
                int bit=r.modifier==0 ? 0 : 1 << (r.modifier-1);
                if (bit!=0 && ((r.held ? modifiers : pressed) & bit)==0) continue;
                for (int zone=0;zone<8;zone++) if (inside[zone] && armed[zone] && matches(r.edge,zone)) {
                    if (candidate==null || (r.edge>=4 && candidate.edge<4)) { candidate=r; selectedZone=zone; }
                }
            }
            if (candidate!=null) {
                armed[selectedZone]=false;
                long id=ids.getAsLong() & Long.MAX_VALUE;
                pending=new Request(id==0 ? 1 : id,scope,candidate,selectedZone,now);
            }
        }
        if (pending!=null && now>=pending.next) { pending.next=now+100; return pending; }
        return null;
    }
}
