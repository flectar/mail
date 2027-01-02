package com.flectar.mail;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;
import static org.junit.Assume.assumeTrue;

import android.app.Activity;
import android.app.Instrumentation;
import android.content.Context;
import android.content.Intent;
import android.os.Build;
import android.os.ParcelFileDescriptor;
import android.os.SystemClock;
import android.util.DisplayMetrics;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry;
import androidx.test.runner.lifecycle.Stage;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.EnumSet;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/** The refresh rate that the app's window asks Android for, as Android has it. */
@RunWith(AndroidJUnit4.class)
public final class RefreshRateTest {
    // The app's window, up to the next one. Android leaves a rate of 0 out.
    private static final Pattern WINDOW = Pattern.compile(
            "^  Window #\\d+ Window\\{[^}]*/com\\.flectar\\.mail\\.FlectarActivity\\}:"
                    + "(?:(?!^  Window #)[\\s\\S])*",
            Pattern.MULTILINE);
    private static final Pattern RATE = Pattern.compile("preferredRefreshRate=([0-9.]+)");

    private final Instrumentation instrumentation = InstrumentationRegistry.getInstrumentation();
    private final Context context = instrumentation.getTargetContext();
    /** The display size to set back, null while the test hasn't changed it. */
    private String density;

    /** Starts a command and leaves its output to be read. */
    private InputStream start(String command) {
        return new ParcelFileDescriptor.AutoCloseInputStream(
                instrumentation.getUiAutomation().executeShellCommand(command));
    }

    private static String read(InputStream stream) throws IOException {
        try (InputStream input = stream) {
            ByteArrayOutputStream all = new ByteArrayOutputStream();
            byte[] part = new byte[65536];
            for (int length; (length = input.read(part)) > 0; ) {
                all.write(part, 0, length);
            }
            return all.toString("UTF-8");
        }
    }

    /** The rate that the window asks for, empty for none and null without a window. */
    private String asked() throws IOException {
        Matcher window = WINDOW.matcher(read(start("dumpsys window windows")));
        if (!window.find()) {
            return null;
        }
        Matcher rate = RATE.matcher(window.group());
        return rate.find() ? rate.group(1) : "";
    }

    private void waitUntilNothingIsAsked(String when, long milliseconds) throws IOException {
        long end = SystemClock.uptimeMillis() + milliseconds;
        String asked;
        while (!"".equals(asked = asked())) {
            assertTrue(when + ": " + asked, SystemClock.uptimeMillis() < end);
            SystemClock.sleep(200);
        }
    }

    /** A finger that comes before the app is in front drags an icon of the home screen. */
    private void waitUntilTheAppIsInFront() {
        AtomicBoolean inFront = new AtomicBoolean();
        long end = SystemClock.uptimeMillis() + 60_000;
        while (!inFront.get()) {
            assertTrue("the app isn't in front", SystemClock.uptimeMillis() < end);
            SystemClock.sleep(200);
            instrumentation.runOnMainSync(() -> {
                for (Activity activity : ActivityLifecycleMonitorRegistry.getInstance()
                        .getActivitiesInStage(Stage.RESUMED)) {
                    inFront.set(activity.hasWindowFocus());
                }
            });
        }
    }

    /** Closes what is open of the app, and returns how much that was. */
    private int closeWindows() {
        AtomicInteger open = new AtomicInteger();
        instrumentation.runOnMainSync(() -> {
            for (Stage stage : EnumSet.complementOf(EnumSet.of(Stage.DESTROYED))) {
                for (Activity activity : ActivityLifecycleMonitorRegistry.getInstance()
                        .getActivitiesInStage(stage)) {
                    open.incrementAndGet();
                    activity.finish();
                }
            }
        });
        return open.get();
    }

    /** The other tests share the process and run without a window. */
    @After
    public void closeTheApp() throws IOException {
        try {
            long end = SystemClock.uptimeMillis() + 20_000;
            while (closeWindows() > 0) {
                assertTrue("the app's window stays", SystemClock.uptimeMillis() < end);
                SystemClock.sleep(200);
            }
        } finally {
            if (density != null) {
                read(start("wm density " + density));
            }
        }
    }

    private static boolean high(String asked) {
        return Float.parseFloat(asked) == 120;
    }

    /** How long a fling holds the rate in milliseconds, and nothing if it got lost. */
    private long held(String fling) throws IOException {
        InputStream finger = start(fling);
        long end = SystemClock.uptimeMillis() + 10_000;
        long since = 0;
        while (true) {
            String asked = asked();
            long now = SystemClock.uptimeMillis();
            boolean high = asked != null && !asked.isEmpty();
            if (high && since == 0) {
                since = now;
            } else if (!high && (since != 0 || now > end)) {
                read(finger);
                return since == 0 ? 0 : now - since;
            }
            assertTrue("after a fling: " + asked, now < end || !high);
            SystemClock.sleep(20);
        }
    }

    @Test
    public void theRateIsHighOnlyWhileSomethingMoves() throws IOException {
        assumeTrue(Build.VERSION.SDK_INT >= Build.VERSION_CODES.R);
        if (Build.VERSION.SDK_INT >= 33) {
            instrumentation.getUiAutomation().grantRuntimePermission(
                    context.getPackageName(), android.Manifest.permission.POST_NOTIFICATIONS);
        }
        // Large enough for the first page to scroll.
        DisplayMetrics screen = context.getResources().getDisplayMetrics();
        // Somebody's own phone may have another size than it came with.
        Matcher own = Pattern.compile("Override density: (\\d+)").matcher(read(start("wm density")));
        density = own.find() ? own.group(1) : "reset";
        read(start("wm density " + screen.heightPixels / 2));
        context.startActivity(new Intent(context, FlectarActivity.class)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
        waitUntilTheAppIsInFront();
        waitUntilNothingIsAsked("a new window", 10_000);

        String swipe = String.format(Locale.ROOT, "input swipe %1$d %2$d %1$d %3$d 4000",
                screen.widthPixels / 2, screen.heightPixels * 3 / 5, screen.heightPixels * 2 / 5);
        for (int round = 1; round <= 2; round++) {
            String asked = "";
            // The app may still be starting, so the first finger can get lost.
            for (int tries = round == 1 ? 5 : 1; tries > 0 && "".equals(asked); tries--) {
                InputStream finger = start(swipe);
                long end = SystemClock.uptimeMillis() + 10_000;
                while ("".equals(asked) && SystemClock.uptimeMillis() < end) {
                    SystemClock.sleep(100);
                    asked = asked();
                }
                read(finger);
            }
            assertNotNull("the window went away", asked);
            assertTrue("a moving finger, round " + round + ": " + asked,
                    !asked.isEmpty() && high(asked));
            waitUntilNothingIsAsked("at rest again, round " + round, 10_000);
        }

        // The finger's tenth of a second and the second after it make 1.1, and a glide comes on
        // top. A slow device can lose movements of a fling, so there are a few, up and down.
        StringBuilder held = new StringBuilder();
        boolean glided = false;
        for (int fling = 0; fling < 6 && !glided; fling++) {
            int from = fling % 2 == 0 ? 7 : 3;
            long time = held(String.format(Locale.ROOT, "input swipe %1$d %2$d %1$d %3$d 100",
                    screen.widthPixels / 2, screen.heightPixels * from / 10,
                    screen.heightPixels * (10 - from) / 10));
            held.append(' ').append(time);
            glided = time > 1_600;
        }
        assertTrue("a page that glides, held for" + held + " ms", glided);

        // A key moves nothing.
        read(start("input keyevent KEYCODE_TAB"));
        for (int look = 0; look < 5; look++) {
            assertEquals("after a key", "", asked());
            SystemClock.sleep(100);
        }
    }
}
