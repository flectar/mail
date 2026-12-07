package com.flectar.mail;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/**
 * Shows the reminders due when {@link Reminders}' alarm goes off, and sets the
 * alarm again after what cancels or moves it: a restart of the device, an
 * update of the app, a change of the clock or the time zone, and the exact
 * alarm permission coming back. Rust uses the activity's mail store if it
 * runs, otherwise one opened without it.
 */
public final class ReminderReceiver extends BroadcastReceiver {
    static {
        System.loadLibrary("flectar_mail_android");
    }

    /** Show what is due and set the next alarm; returns once done. */
    private static native void nativeRemind(Context context);

    @Override
    public void onReceive(Context context, Intent intent) {
        Context application = context.getApplicationContext();
        PendingResult pending = goAsync();
        new Thread(() -> {
            try {
                nativeRemind(application);
            } finally {
                pending.finish();
            }
        }, "flectar-mail-reminders").start();
    }
}
