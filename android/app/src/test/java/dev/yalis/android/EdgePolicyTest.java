package dev.yalis.android;

import org.junit.Test;
import static org.junit.Assert.*;
import java.util.*;
import java.util.concurrent.atomic.AtomicLong;

public class EdgePolicyTest {
    private static final String PEER="11111111111111111111111111111111";
    private static final Set<String> READY=new HashSet<>(Arrays.asList("host",PEER));
    private static EdgePolicy engine() {AtomicLong id=new AtomicLong(40);return new EdgePolicy(id::incrementAndGet);}
    private static EdgePolicy.Rule left(boolean held) {return new EdgePolicy.Rule("host",true,0,1,held);}
    private static void configure(EdgePolicy p,List<EdgePolicy.Rule> rules,int mask,long counters) {
        p.configure("run/1/1",rules,READY,mask,counters,0);
        assertNull(p.tick(mask,counters,100));
    }
    @Test public void heldKeyArrivalRetriesSameIdentityAndCannotCrossFocusScope() {
        EdgePolicy p=engine();List<EdgePolicy.Rule> rules=Arrays.asList(left(true));configure(p,rules,1,1);
        p.hover(0,true,110);EdgePolicy.Request first=p.tick(1,1,110);
        assertNotNull(first);assertEquals("host",first.target);
        assertNull(p.tick(1,1,209));assertSame(first,p.tick(1,1,210));
        p.configure("run/1/2",rules,READY,1,1,220);p.hover(0,true,221);
        assertNull(p.tick(1,1,320)); // Already at the edge on focus arrival.
        p.hover(0,false,330);p.hover(0,true,340);
        EdgePolicy.Request next=p.tick(1,1,340);
        assertNotNull(next);assertNotEquals(first.id,next.id);assertEquals("run/1/2",next.scope);
    }
    @Test public void freshKeyRequiresPressAtEdgeIncludingACompleteTapBetweenPolls() {
        EdgePolicy p=engine();configure(p,Arrays.asList(left(false)),1,1);
        p.hover(0,true,110);assertNull(p.tick(1,1,110));
        assertNull(p.tick(0,1,120));
        // Native helper confirmed down+up; final mask is zero, press count grew.
        assertNotNull(p.tick(0,2,130));
        p.hover(0,false,140);assertNull(p.tick(0,2,140));
        p.hover(0,true,150);assertNull(p.tick(0,2,150));
    }
    @Test public void focusArrivalAtEdgeNeverBouncesAndDisabledRulesDoNothing() {
        EdgePolicy p=engine();EdgePolicy.Rule noKey=new EdgePolicy.Rule("host",true,0,0,false);
        p.configure("scope",Arrays.asList(noKey),READY,0,0,0);
        p.hover(0,true,10);assertNull(p.tick(0,0,100));assertNull(p.tick(0,0,200));
        p.hover(0,false,210);p.hover(0,true,220);assertNotNull(p.tick(0,0,220));
        p.reset();configure(p,Arrays.asList(new EdgePolicy.Rule("host",false,0,0,false)),0,0);
        p.hover(0,true,110);assertNull(p.tick(0,0,110));
    }
    @Test public void cornerWinsOverAdjacentWholeEdgeAndUnavailableTargetsNeverSwitch() {
        EdgePolicy p=engine();List<EdgePolicy.Rule> rules=Arrays.asList(left(true),new EdgePolicy.Rule(PEER,true,4,1,true));
        configure(p,rules,1,1);p.hover(4,true,110);
        assertEquals(PEER,p.tick(1,1,110).target);
        p.configure("run/1/1",rules,Collections.singleton("host"),1,1,120);
        p.hover(4,true,130);assertNull(p.tick(1,1,220));
        p.hover(4,false,230);p.hover(4,true,240);assertEquals("host",p.tick(1,1,240).target);
    }
    @Test public void reconnectReadinessAloneCannotSwitchAndHeldReleaseCancelsRetries() {
        EdgePolicy p=engine();List<EdgePolicy.Rule> rules=Arrays.asList(left(true));
        p.configure("scope",rules,Collections.emptySet(),1,1,0);p.hover(0,true,10);
        p.configure("scope",rules,READY,1,1,100);p.hover(0,true,101);
        assertNull(p.tick(1,1,200));p.hover(0,false,210);p.hover(0,true,220);
        assertNotNull(p.tick(1,1,220));assertNull(p.tick(0,1,320));
        assertNull(p.tick(1,2,1300)); // No retry or second action after expiration.
    }
    @Test public void modifierCounterWrapStillDetectsOneTapAndStaleWindowEventsCannotArm() {
        EdgePolicy p=engine();configure(p,Arrays.asList(left(false)),0,4095);
        p.hover(0,true,-1);assertNull(p.tick(0,0,110));
        p.hover(0,false,120);p.hover(0,true,130);assertNull(p.tick(0,0,130));
        assertNotNull(p.tick(0,1,140));
    }
    @Test public void ambiguousBindingsAndUntrustedIdentitiesAreRejected() {
        assertThrows(IllegalArgumentException.class,()->EdgePolicy.validate(Arrays.asList(left(true),new EdgePolicy.Rule(PEER,true,0,1,false))));
        assertThrows(IllegalArgumentException.class,()->new EdgePolicy.Rule("Device label",true,0,1,true));
        assertThrows(IllegalArgumentException.class,()->new EdgePolicy.Rule("00000000000000000000000000000000",true,0,1,true));
        assertThrows(IllegalArgumentException.class,()->EdgePolicy.validate(Arrays.asList(left(true),left(false))));
        EdgePolicy.validate(Arrays.asList(left(true),new EdgePolicy.Rule(PEER,false,0,1,true)));
    }
}
