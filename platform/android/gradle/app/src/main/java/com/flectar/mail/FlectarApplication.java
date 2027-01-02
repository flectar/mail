package com.flectar.mail;

import android.app.Application;
import android.content.Context;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.util.Log;

import dalvik.system.BaseDexClassLoader;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;

import org.json.JSONException;
import org.json.JSONObject;

/**
 * Loads the app, which the package holds as two libraries: one in Flectar
 * Mail's own look, and one in the Material look for when Settings chose it
 * (src/system_look.rs). A process runs one of them, so it is picked here,
 * before any activity, job or receiver exists, and every native method
 * resolves in the one loaded here. NativeActivity starts the window through
 * libflectar_mail_entry.so, which passes the start on to that library
 * (platform/android/entry.c).
 *
 * <p>A start in the Material look that didn't finish takes the choice back
 * to Flectar Mail's own look here, so that no look can keep the app from
 * opening (src/system_look/guard.rs).
 *
 * <p>Android runs no onCreate of this class in a process it starts for a
 * backup or a transfer to another device (restricted backup mode,
 * https://developer.android.com/identity/data/autobackup). Whatever of the app
 * starts in such a process loads Flectar Mail's own look for itself
 * ({@link #loadIfNone}).
 */
public final class FlectarApplication extends Application {
    private static final String TAG = "flectar-mail";
    /** The app in Flectar Mail's own look. */
    static final String OWN_LOOK = "flectar_mail_android";
    /** The app in the Material look. */
    static final String MATERIAL_LOOK = "flectar_mail_android_look";
    /** Settings saves a few bytes; a longer file is no choice of its. */
    private static final int CHOICE_LIMIT = 4096;

    private static volatile boolean runsMaterialLook;
    private static volatile boolean materialLookFailed;
    /** Whether this process has loaded the app. Guarded by the class. */
    private static boolean loaded;
    /** Whether onCreate loaded it, as in every process that ran one. */
    private static volatile boolean loadedAsItStarted;
    /** How many windows of the app this process has open. The main thread's. */
    private static int windows;

    @Override
    public void onCreate() {
        super.onCreate();
        sampleMailOnFirstStart();
        loadedAsItStarted = loadLook(this);
    }

    /** Made-up mail to swipe on, so that nobody has to sign in to try it. */
    private void sampleMailOnFirstStart() {
        if (!getPackageName().startsWith("com.flectar.mail.rate")) {
            return;
        }
        File data = new File(getFilesDir(), "data");
        File mailbox = new File(data, "flectar-mail.db");
        if (mailbox.exists()) {
            return;
        }
        data.mkdirs();
        File copy = new File(data, "flectar-mail.db.copy");
        try (InputStream input = getAssets().open("sample-mail.db");
                FileOutputStream output = new FileOutputStream(copy)) {
            byte[] bytes = new byte[1 << 16];
            for (int count = input.read(bytes); count > 0; count = input.read(bytes)) {
                output.write(bytes, 0, count);
            }
        } catch (IOException error) {
            Log.w(TAG, "the sample mail can't be copied", error);
            copy.delete();
            return;
        }
        copy.renameTo(mailbox);
        Log.i(TAG, "the sample mail is in place");
    }

    /**
     * Load the app in the look to start in. Returns whether it did, which it
     * does unless the process has loaded the app already.
     */
    private static synchronized boolean loadLook(Context context) {
        if (loaded) {
            return false;
        }
        File choice = choiceFile(context);
        if (materialLookSaved(choice)
                && materialLookPackaged()
                && !wentBack(choice, guardFile(context))) {
            try {
                System.loadLibrary(MATERIAL_LOOK);
                runsMaterialLook = true;
                loaded = true;
                return true;
            } catch (UnsatisfiedLinkError error) {
                // The app starts in its own look, and Settings says why.
                Log.e(TAG, "the Material look didn't load", error);
                materialLookFailed = true;
            }
        }
        System.loadLibrary(OWN_LOOK);
        loaded = true;
        return true;
    }

    /** Whether the app was loaded as the process started, in the look to start in. */
    static boolean loadedAsItStarted() {
        return loadedAsItStarted;
    }

    /**
     * For every class that Android starts and that calls into the app, as the
     * class loads: the app in Flectar Mail's own look, if this process has
     * loaded none. onCreate has loaded one in every process but one that
     * Android started in restricted backup mode.
     */
    static synchronized void loadIfNone() {
        if (!loaded) {
            System.loadLibrary(OWN_LOOK);
            loaded = true;
        }
    }

    /** Where Settings saves the look to start in. */
    static File choiceFile(Context context) {
        return new File(new File(context.getFilesDir(), "data"), "look.json");
    }

    /**
     * Where the app in the Material look keeps the guard of its start:
     * beside the choice, from before its window exists until the window has
     * been in front of the user for a while.
     */
    static File guardFile(Context context) {
        return new File(new File(context.getFilesDir(), "data"), "look.guard");
    }

    /**
     * Whether the choice is back at Flectar Mail's own look because the last
     * start in the Material look didn't finish: it left its guard behind.
     * This process is new and the app runs in one, so the start that wrote
     * the guard is gone. The choice then says what happened, for Settings to
     * tell, as src/system_look.rs writes it where the program picks the look.
     */
    static boolean wentBack(File choice, File guard) {
        if (!guard.exists()) {
            return false;
        }
        // A choice that can't be saved keeps its guard, and the next start
        // comes here again.
        File saving = new File(choice.getPath() + ".tmp");
        try (FileOutputStream output = new FileOutputStream(saving)) {
            String saved = new JSONObject()
                    .put("look", "flectar")
                    .put("stopped", "material")
                    .toString();
            output.write((saved + "\n").getBytes(StandardCharsets.UTF_8));
            output.getFD().sync();
        } catch (IOException | JSONException error) {
            Log.w(TAG, "the look to start in can't be saved", error);
            saving.delete();
            return true;
        }
        if (saving.renameTo(choice)) {
            guard.delete();
        } else {
            Log.w(TAG, "the look to start in can't be saved");
            saving.delete();
        }
        Log.w(TAG, "the last start in the Material look didn't finish");
        return true;
    }

    /**
     * Whether {@code choice} names the Material look. Anything else starts
     * Flectar Mail's own look, as no file does, which is all most devices
     * have.
     */
    static boolean materialLookSaved(File choice) {
        long length = choice.length();
        if (length == 0 || length > CHOICE_LIMIT) {
            return false;
        }
        byte[] bytes = new byte[(int) length];
        int read = 0;
        try (InputStream input = new FileInputStream(choice)) {
            while (read < bytes.length) {
                int count = input.read(bytes, read, bytes.length - read);
                if (count < 0) {
                    break;
                }
                read += count;
            }
            String text = new String(bytes, 0, read, StandardCharsets.UTF_8);
            return "material".equals(new JSONObject(text).optString("look"));
        } catch (IOException | JSONException error) {
            Log.w(TAG, "the saved look can't be read", error);
            return false;
        }
    }

    /** Called from Rust too: whether the package holds the app in the Material look. */
    static boolean materialLookPackaged() {
        ClassLoader loader = FlectarApplication.class.getClassLoader();
        return loader instanceof BaseDexClassLoader
                && ((BaseDexClassLoader) loader).findLibrary(MATERIAL_LOOK) != null;
    }

    /**
     * Called from Rust: whether the Material look was the saved one and its
     * library didn't load, so that this process runs Flectar Mail's own.
     */
    static boolean materialLookFailed() {
        return materialLookFailed;
    }

    /** Whether this process runs the app in the Material look. */
    static boolean runsMaterialLook() {
        return runsMaterialLook;
    }

    /** A window of the app opens: FlectarActivity is created. */
    static void windowOpened() {
        windows += 1;
    }

    /**
     * A window of the app closed: FlectarActivity is gone, and so is its
     * thread. With no window left, a saved look other than the one this
     * process runs is another library, which only a new process loads, so
     * this process ends here and the app next opens in the saved look.
     * Android ends a process without a window whenever it likes as well.
     *
     * <p>So does a process whose start in the Material look failed. The app
     * takes its guard along when its window closes in order, so with no
     * window left a guard that is still there was left by an error or a
     * panic, which closes the window and keeps the process. The next start
     * then is a new process, which finds the guard and goes back to Flectar
     * Mail's own look.
     *
     * <p>Android may take a closed window away only after the next one
     * opened. That one keeps the process, and decides when it closes.
     */
    static void windowClosed(Context context) {
        windows -= 1;
        if (windows > 0) {
            return;
        }
        boolean material = materialLookSaved(choiceFile(context)) && materialLookPackaged();
        boolean failed = runsMaterialLook && guardFile(context).exists();
        if (material != runsMaterialLook || failed) {
            // Once Android has heard that the activity is gone, and unless a
            // window opened meanwhile.
            new Handler(Looper.getMainLooper()).post(() -> {
                if (windows == 0) {
                    Process.killProcess(Process.myPid());
                }
            });
        }
    }
}
