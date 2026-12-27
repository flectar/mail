# For the package with the tests alone. Android's build takes nothing out of it.

# androidx.test marks methods with these for Error Prone, which checks code
# while it compiles. Nothing reads them in a running app.
-dontwarn com.google.errorprone.annotations.CanIgnoreReturnValue
-dontwarn com.google.errorprone.annotations.MustBeClosed
