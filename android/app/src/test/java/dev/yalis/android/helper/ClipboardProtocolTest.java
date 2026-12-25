package dev.yalis.android.helper;

import java.io.*;
import java.nio.charset.CharacterCodingException;
import org.junit.Test;
import static org.junit.Assert.*;

public class ClipboardProtocolTest {
    @Test public void rejectsOversizedTruncatedAndMalformedTextWithoutTruncating() throws Exception {
        assertThrows(IOException.class, () -> ClipboardProtocol.read(new DataInputStream(new ByteArrayInputStream(new byte[]{0,4,0,1})), ClipboardProtocol.LIMIT));
        assertThrows(IOException.class, () -> ClipboardProtocol.read(new DataInputStream(new ByteArrayInputStream(new byte[]{0,0,0,2,1})), ClipboardProtocol.LIMIT));
        assertThrows(CharacterCodingException.class, () -> ClipboardProtocol.text(new byte[]{(byte)0xc3}));
        assertThrows(CharacterCodingException.class, () -> ClipboardProtocol.bytes("\ud800"));
        assertThrows(IOException.class, () -> ClipboardProtocol.bytes("é".repeat(ClipboardProtocol.LIMIT)));
        String text = "YALIS Ç 😀\r\nsecond line";
        assertEquals(text, ClipboardProtocol.text(ClipboardProtocol.bytes(text)));
    }
    @Test public void focusTokenRejectsMissingNullAndAmbiguousWindowsAndTracksWindowIdentity() throws Exception {
        byte[] first = ClipboardProtocol.focusToken("Display 0\n  mCurrentFocus=Window{abc title}\n");
        assertEquals(32, first.length);
        assertArrayEquals(first, ClipboardProtocol.focusToken("Unrelated metadata changed\n mCurrentFocus=Window{abc title}\n"));
        assertFalse(java.util.Arrays.equals(first, ClipboardProtocol.focusToken("mCurrentFocus=Window{def title}")));
        assertThrows(IOException.class, () -> ClipboardProtocol.focusToken("mCurrentFocus=null"));
        assertThrows(IOException.class, () -> ClipboardProtocol.focusToken("No focus information"));
        assertThrows(IOException.class, () -> ClipboardProtocol.focusToken("mCurrentFocus=Window{a}\nmCurrentFocus=Window{b}"));
    }
}
