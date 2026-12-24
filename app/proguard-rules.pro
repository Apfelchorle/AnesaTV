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

# Torrent backend (anesa-core) JNI + JS bridge entry points.
-keep class com.amarullz.androidtv.animetvjmto.AnesaCore {
  native <methods>;
}
-keepclassmembers class com.amarullz.androidtv.animetvjmto.AnimeView$JSViewApi {
  @android.webkit.JavascriptInterface <methods>;
}

# Called from Rust through JNI.
-keep, includedescriptorclasses class org.rustls.platformverifier.** { *; }

# NextLib FFmpeg decoder JNI entry points and native-to-Java callbacks.
# Native code resolves these classes/methods by name, so release minification
# must preserve them.
-keepclasseswithmembernames,includedescriptorclasses class * {
    native <methods>;
}
-keep class androidx.media3.decoder.VideoDecoderOutputBuffer { *; }
-keep class io.github.anilbeesetti.nextlib.media3ext.ffdecoder.FfmpegLibrary { *; }
-keep class io.github.anilbeesetti.nextlib.media3ext.ffdecoder.FfmpegAudioDecoder { *; }
-keep class io.github.anilbeesetti.nextlib.media3ext.ffdecoder.FfmpegVideoDecoder { *; }
-keep class io.github.anilbeesetti.nextlib.media3ext.ffdecoder.FfmpegProgressiveMediaExtractor { *; }
-keep class io.github.anilbeesetti.nextlib.media3ext.ffdecoder.FfmpegSubtitleDecoder { *; }

# Uncomment this to preserve the line number information for
# debugging stack traces.
#-keepattributes SourceFile,LineNumberTable

# If you keep the line number information, uncomment this to
# hide the original source file name.
#-renamesourcefileattribute SourceFile