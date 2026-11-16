# Add project specific ProGuard rules here.
# You can control the set of applied configuration files using the
# proguardFiles setting in build.gradle.
#
# For more details, see
#   http://developer.android.com/guide/developing/tools/proguard.html

# If your project uses WebView with JS, uncomment the following
# and specify the fully qualified class name to the JavaScript interface
# class:
#-keepclassmembers class fqcn.of.javascript.interface.for.webview {
#   public *;
#}

# Uncomment this to preserve the line number information for
# debugging stack traces.
#-keepattributes SourceFile,LineNumberTable

# If you keep the line number information, uncomment this to
# hide the original source file name.
#-renamesourcefileattribute SourceFile

# Tauri's Rust side calls this over JNI. The tauri build script writes the
# same rule to the git-ignored proguard-tauri.pro, but only when it runs,
# and CI keeps it from rerunning; without the rule R8 strips the method
# and the app aborts on launch.
-keep class dev.atrium.edge.TauriActivity {
  public app.tauri.plugin.PluginManager getPluginManager();
}

# The Today widget wakes the app's Rust side and runs its background
# refresh over JNI: the native methods must keep their names
# (Java_dev_atrium_edge_widget_WidgetBridge_wake, _refresh).
-keepclasseswithmembernames class dev.atrium.edge.widget.WidgetBridge {
  native <methods>;
}
