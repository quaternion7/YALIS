package dev.yalis.android;
import org.junit.Test;
import static org.junit.Assert.*;
public class DebuggingAddressTest {
    @Test public void parsesPhoneAndLoopbackAddresses() {
        assertEquals(37271, DebuggingAddress.parse("192.0.2.10:37271").port);
        assertEquals("127.0.0.1", DebuggingAddress.parse("127.0.0.1:40000").host);
    }
    @Test public void rejectsCommandsAndInvalidAddresses() {
        for (String bad : new String[]{"localhost:5555", "192.168.1.999:5555", "1.2.3.4:0", "1.2.3.4:65536", "1.2.3.4:42;id", "1.2.3.4:42\nfoo"}) {
            assertThrows(IllegalArgumentException.class, () -> DebuggingAddress.parse(bad));
        }
    }
}
