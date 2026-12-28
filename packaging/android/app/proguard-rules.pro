# The Rust library exports its functions under this class's name.
-keepclasseswithmembernames,includedescriptorclasses class * {
    native <methods>;
}

-keep class * extends androidx.work.ListenableWorker {
    public <init>(android.content.Context, androidx.work.WorkerParameters);
}
