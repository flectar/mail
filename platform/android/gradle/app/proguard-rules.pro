# R8 leaves out the Java that no code reaches, and can't see what is asked for
# by name. Google's libraries bring the rules for their own classes.

# Rust asks for the app's classes and methods by name (src/java.rs), and Java
# finds the native ones by theirs.
-keep class com.flectar.mail.** { *; }

# A crash report names the classes and lines it came through. The app's source
# is open, so other names would hide nothing. When R8 optimizes, it numbers the
# lines anew, and a report can be read only with that build's mapping.txt.
-dontobfuscate
-dontoptimize
-keepattributes SourceFile,LineNumberTable
