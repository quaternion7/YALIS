// Session only. Report edge bands, never a stream of pointer coordinates.
// Use KWin's opaque window identity, never the title or the application name.
(function () {
    var last = "";
    function band(pos, size) {
        if (pos < 2) return 0;
        if (pos < 8) return 1;
        if (pos >= size - 2) return 4;
        if (pos >= size - 8) return 3;
        return 2;
    }
    function update() {
        var area = workspace.virtualScreenGeometry;
        var cursor = workspace.cursorPos;
        var active = workspace.windowActivated ? workspace.activeWindow : workspace.activeClient;
        var id = active && active.internalId ? String(active.internalId) : "";
        var state = String(band(cursor.x - area.x, area.width)) +
                    String(band(cursor.y - area.y, area.height)) + id;
        if (state !== last) {
            last = state;
            callDBus("@BUS@", "/org/yalis/Seat", "org.yalis.Seat", "Changed", state);
        }
    }
    workspace.cursorPosChanged.connect(update);
    workspace.virtualScreenGeometryChanged.connect(update);
    (workspace.windowActivated || workspace.clientActivated).connect(update);
    update();
})();
