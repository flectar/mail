# For the shrunk package alone, on top of the release's rules. Android's build
# leaves a library out of the package with the tests when the app has it too,
# also after R8 took parts of it out of the app. So the app has to keep whole
# what the tests use of those libraries. These rules only add classes: whatever
# the release lacks of others, the shrunk package lacks as well.

# androidx.test marks its steps in traces and waits with these futures.
-keep class androidx.tracing.** { *; }
-keep class androidx.concurrent.futures.** { *; }
-keep class com.google.common.util.concurrent.ListenableFuture { *; }

# androidx.test is written in Kotlin.
-keep class kotlin.** { *; }
-keep class kotlinx.coroutines.** { *; }
