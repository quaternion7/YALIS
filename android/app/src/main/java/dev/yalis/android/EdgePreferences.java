package dev.yalis.android;

import android.content.SharedPreferences;
import org.json.*;
import java.util.*;

/** Phone-local rules keyed by enrollment identity, never label or device index. */
final class EdgePreferences {
    static final String KEY="deviceEdges";
    static boolean enabled(SharedPreferences settings){return settings.getBoolean("edgeSwitchingEnabled",true);}
    static boolean setEnabled(SharedPreferences settings,boolean enabled){return settings.edit().putBoolean("edgeSwitchingEnabled",enabled).commit();}
    static String target(JSONObject target) throws JSONException {
        String kind=target.getString("kind");
        if (kind.equals("host") && !target.has("id")) return "host";
        if (kind.equals("peer")) {
            String id=target.getString("id");
            if (!id.equals("host") && EdgePolicy.validTarget(id)) return id;
        }
        throw new JSONException("Invalid device identity");
    }
    static JSONObject target(String target) throws JSONException {
        JSONObject out=new JSONObject().put("kind",target.equals("host") ? "host" : "peer");
        if (!target.equals("host")) out.put("id",target);
        return out;
    }
    static int index(String[] values,String value) throws JSONException {
        for (int n=0;n<values.length;n++) if (values[n].equals(value)) return n;
        throw new JSONException("Invalid screen edge option");
    }
    static List<EdgePolicy.Rule> load(SharedPreferences settings) throws JSONException {
        JSONArray array=new JSONArray(settings.getString(KEY,"[]"));
        if (array.length()>17) throw new JSONException("Too many screen edge rules");
        List<EdgePolicy.Rule> rules=new ArrayList<>();
        for (int n=0;n<array.length();n++) {
            JSONObject r=array.getJSONObject(n);
            rules.add(new EdgePolicy.Rule(target(r.getJSONObject("target")),r.getBoolean("enabled"),
                index(EdgePolicy.EDGES,r.getString("edge")),index(EdgePolicy.MODIFIERS,r.getString("modifier")),r.getBoolean("allow_held_key")));
        }
        EdgePolicy.validate(rules); return rules;
    }
    static EdgePolicy.Rule get(List<EdgePolicy.Rule> rules,String target) {
        for (EdgePolicy.Rule r:rules) if (r.target.equals(target)) return r;
        return new EdgePolicy.Rule(target,false,0,1,false);
    }
    static void save(SharedPreferences settings,EdgePolicy.Rule rule) throws JSONException {
        List<EdgePolicy.Rule> rules=load(settings); rules.removeIf(r->r.target.equals(rule.target)); rules.add(rule);
        EdgePolicy.validate(rules);
        JSONArray array=new JSONArray();
        for (EdgePolicy.Rule r:rules) array.put(new JSONObject().put("target",target(r.target)).put("enabled",r.enabled)
            .put("edge",EdgePolicy.EDGES[r.edge]).put("modifier",EdgePolicy.MODIFIERS[r.modifier]).put("allow_held_key",r.held));
        settings.edit().putString(KEY,array.toString()).apply();
    }
}
