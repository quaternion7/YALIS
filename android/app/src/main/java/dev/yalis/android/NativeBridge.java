package dev.yalis.android;

final class NativeBridge {
    static { System.loadLibrary("yalis_android"); }
    private NativeBridge() {}
    static native String identity(String privateDirectory) throws java.io.IOException;
    static native String run(String configuration, int ownedSocketFd);
    static native String status();
    static native String events();
    static native String interactions(String poll);
    static native String audio(String poll);
    static native boolean connected();
    static native boolean inputIdle();
    static native long edgeInput(); // recent active route, confirmed modifier mask and press counters only
    static native void begin();
    static native void stop();
}
