package com.flectar.mail;

import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;
import static org.junit.Assume.assumeTrue;

import android.app.Activity;
import android.app.Application;
import android.app.Instrumentation;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.graphics.Bitmap;
import android.os.Build;
import android.os.Bundle;
import android.os.SystemClock;
import android.view.WindowManager;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import org.junit.Test;
import org.junit.runner.RunWith;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import java.util.function.BooleanSupplier;

/** Hide from screen sharing, on the app's own window. */
@RunWith(AndroidJUnit4.class)
public final class ScreenSharingTest {
    private static final String HIDDEN = "hiddenFromScreenSharing";

    private final Instrumentation instrumentation = InstrumentationRegistry.getInstrumentation();
    private final Context context = instrumentation.getTargetContext();
    private final SharedPreferences kept =
            context.getSharedPreferences("window", Context.MODE_PRIVATE);

    private static boolean secure(Activity activity) {
        return (activity.getWindow().getAttributes().flags
                & WindowManager.LayoutParams.FLAG_SECURE) != 0;
    }

    private static void waitFor(String what, BooleanSupplier happened) {
        long end = SystemClock.uptimeMillis() + 60_000;
        while (!happened.getAsBoolean()) {
            assertTrue(what, SystemClock.uptimeMillis() < end);
            SystemClock.sleep(200);
        }
    }

    /** Whether a screenshot has nothing but black where the app's page is. */
    private boolean empty() {
        Bitmap taken = instrumentation.getUiAutomation().takeScreenshot();
        assertNotNull("a screenshot", taken);
        Bitmap picture = taken.copy(Bitmap.Config.ARGB_8888, false);
        // The system's own bars are above and below.
        for (int y = picture.getHeight() / 5; y < picture.getHeight() * 4 / 5; y += 8) {
            for (int x = 0; x < picture.getWidth(); x += 8) {
                if ((picture.getPixel(x, y) & 0xffffff) != 0) {
                    return false;
                }
            }
        }
        return true;
    }

    /** The app starts once in the tests' process, so this is one test. */
    @Test
    public void screenshotsOfAHiddenWindowAreEmpty() throws Exception {
        assumeTrue(Build.VERSION.SDK_INT >= 29);
        if (Build.VERSION.SDK_INT >= 33) {
            instrumentation.getUiAutomation().grantRuntimePermission(
                    context.getPackageName(), android.Manifest.permission.POST_NOTIFICATIONS);
        }
        assertTrue(kept.edit().putBoolean(HIDDEN, true).commit());
        CompletableFuture<Boolean> secureFromTheStart = new CompletableFuture<>();
        CompletableFuture<Activity> opened = new CompletableFuture<>();
        ((Application) context.getApplicationContext()).registerActivityLifecycleCallbacks(
                new Callbacks() {
                    @Override
                    public void onActivityPostCreated(Activity activity, Bundle state) {
                        if (activity instanceof FlectarActivity) {
                            secureFromTheStart.complete(secure(activity));
                            opened.complete(activity);
                        }
                    }
                });
        context.startActivity(new Intent(context, FlectarActivity.class)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
        FlectarActivity activity = (FlectarActivity) opened.get(60, TimeUnit.SECONDS);
        assertTrue("the choice counts before the first picture", secureFromTheStart.get());

        // The app's own settings are new here, where the switch is off.
        waitFor("the app's saved choice", () -> !kept.getBoolean(HIDDEN, true));
        waitFor("the app on a screenshot", () -> !empty());
        assertFalse(secure(activity));

        activity.hideFromScreenSharing(true, true);
        assertTrue(kept.getBoolean(HIDDEN, false));
        waitFor("an empty screenshot", this::empty);

        // As after a launch that failed.
        activity.hideFromScreenSharing(false, false);
        waitFor("the app on a screenshot for now", () -> !empty());
        assertTrue("the kept choice stays", kept.getBoolean(HIDDEN, false));

        activity.hideFromScreenSharing(false, true);
        assertFalse(kept.getBoolean(HIDDEN, true));
        waitFor("the app on a screenshot again", () -> !empty());
    }

    private abstract static class Callbacks implements Application.ActivityLifecycleCallbacks {
        @Override
        public void onActivityCreated(Activity activity, Bundle state) {}

        @Override
        public void onActivityStarted(Activity activity) {}

        @Override
        public void onActivityResumed(Activity activity) {}

        @Override
        public void onActivityPaused(Activity activity) {}

        @Override
        public void onActivityStopped(Activity activity) {}

        @Override
        public void onActivitySaveInstanceState(Activity activity, Bundle state) {}

        @Override
        public void onActivityDestroyed(Activity activity) {}
    }
}
