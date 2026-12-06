package com.flectar.mail;

import android.app.Activity;
import android.app.NotificationManager;
import android.content.ActivityNotFoundException;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;

/**
 * A reminder's Join button. Android lets only an activity open another app
 * for a notification, so this one, which shows nothing, has Rust dismiss the
 * reminder and opens the meeting link the event has now.
 */
public final class JoinActivity extends Activity {
    static {
        System.loadLibrary("flectar_mail_android");
    }

    /** Dismiss the reminder {@code request} is from; the link to open, or null. */
    private static native String nativeJoin(Context context, String request);

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Intent intent = getIntent();
        String request = Notifications.request(intent);
        String tag = intent.getStringExtra(Notifications.EXTRA_TAG);
        if (tag != null) {
            getSystemService(NotificationManager.class).cancel(tag, 0);
        }
        if (request == null) {
            finish();
            return;
        }
        Context application = getApplicationContext();
        new Thread(() -> {
            String link = nativeJoin(application, request);
            // The dismissal reaches the calendar's server with the next
            // check, which this asks for as soon as there is a network.
            MailChecks.checkSoon(application);
            runOnUiThread(() -> {
                if (link != null) {
                    open(link);
                }
                finish();
            });
        }, "flectar-mail-join").start();
    }

    private void open(String link) {
        try {
            startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse(link))
                    .addCategory(Intent.CATEGORY_BROWSABLE)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
        } catch (ActivityNotFoundException error) {
            // No app opens such links.
        }
    }
}
