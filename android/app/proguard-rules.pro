# Called from Rust by name.
-keepclassmembers class * implements org.trueopenseat.ipcam.NativeBridge$Callback {
    public java.lang.String onCommand(java.lang.String, java.lang.String);
    public void onDemand(int, int, int, int);
}
