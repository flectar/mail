// What NativeActivity loads and starts, under the name every launcher entry
// gives it in the manifest. The app itself is one of two libraries, one for
// each look, and FlectarApplication loaded the one to start in before any
// activity existed. This passes the window's start on to that one.
#include <android/log.h>
#include <android/native_activity.h>
#include <dlfcn.h>
#include <jni.h>
#include <stdlib.h>

// The app's own start in `library`, if this process has loaded it.
// RTLD_NOLOAD never loads one: a process runs the app in one look.
static ANativeActivity_createFunc *loaded_start(const char *library) {
    void *handle = dlopen(library, RTLD_NOW | RTLD_NOLOAD);
    if (handle == NULL) {
        return NULL;
    }
    return (ANativeActivity_createFunc *)dlsym(handle, "ANativeActivity_onCreate");
}

JNIEXPORT void ANativeActivity_onCreate(ANativeActivity *activity, void *saved_state,
                                        size_t saved_state_size) {
    ANativeActivity_createFunc *start = loaded_start("libflectar_mail_android_look.so");
    if (start == NULL) {
        start = loaded_start("libflectar_mail_android.so");
    }
    if (start == NULL) {
        __android_log_write(ANDROID_LOG_FATAL, "flectar-mail",
                            "FlectarApplication has loaded neither library of the app");
        abort();
    }
    start(activity, saved_state, saved_state_size);
}
