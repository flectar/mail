package com.flectar.mail;

import android.app.UiAutomation;
import android.content.Context;
import android.content.Intent;
import android.os.ParcelFileDescriptor;
import android.util.Log;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;

import org.junit.Test;
import org.junit.runner.RunWith;

/** A look, not a test of ours: how far Google's own windows get. */
@RunWith(AndroidJUnit4.class)
public final class GoogleProbe {
    private final UiAutomation automation = InstrumentationRegistry.getInstrumentation().getUiAutomation();

    private String shell(String command) throws Exception {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        try (InputStream in = new ParcelFileDescriptor.AutoCloseInputStream(automation.executeShellCommand(command))) {
            byte[] some = new byte[8192];
            for (int n = in.read(some); n >= 0; n = in.read(some)) out.write(some, 0, n);
        }
        return out.toString("UTF-8");
    }

    private void look(String name, int seconds) throws Exception {
        String before = "";
        for (int i = 0; i < seconds; i++) {
            StringBuilder top = new StringBuilder();
            for (String line : shell("dumpsys activity activities").split("\n")) {
                if (line.contains("ResumedActivity")) top.append(line.trim()).append(" | ");
            }
            if (!top.toString().equals(before)) {
                before = top.toString();
                Log.i("google-probe", name + " after " + i + " s: " + before);
                Thread.sleep(1500);
                shell("screencap -p /data/local/tmp/" + name + "-" + i + ".png");
            }
            Thread.sleep(1000);
        }
        shell("screencap -p /data/local/tmp/" + name + "-end.png");
    }

    private FlectarActivity open() {
        Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();
        return (FlectarActivity) InstrumentationRegistry.getInstrumentation().startActivitySync(
                new Intent(context, FlectarActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
    }

    @Test
    public void signIn() throws Exception {
        FlectarActivity activity = open();
        Thread.sleep(5000);
        activity.authorizeGoogle(new String[] {"https://mail.google.com/"}, "", 7, true);
        look("sign-in", 40);
    }

    @Test
    public void scanner() throws Exception {
        FlectarActivity activity = open();
        Thread.sleep(5000);
        Log.i("google-probe", "scanner available: " + QrScanner.available(activity));
        QrScanner.scan(activity);
        look("scanner", 75);
    }
}
