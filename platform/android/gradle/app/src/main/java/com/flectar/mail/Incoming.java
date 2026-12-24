package com.flectar.mail;

import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ProviderInfo;
import android.net.Uri;
import android.os.Build;
import android.util.Log;

import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Set;

/**
 * Mail links tapped in other apps, and what other apps share, which each
 * start a new message. Rust checks every field, and nothing is sent without
 * the user. Any app can send these, so whatever can't be read as Android
 * documents it is left out.
 */
final class Incoming {
    static {
        FlectarApplication.loadIfNone();
    }

    /** The mailto link, or null for something shared. */
    final String link;
    final String[] to;
    final String[] cc;
    final String[] bcc;
    final String subject;
    final String text;
    /** The addresses of the shared files, as the other app gave them. */
    final String[] files;

    private Incoming(Intent intent, String link) {
        this.link = link;
        to = addresses(intent, Intent.EXTRA_EMAIL);
        cc = addresses(intent, Intent.EXTRA_CC);
        bcc = addresses(intent, Intent.EXTRA_BCC);
        subject = text(intent, Intent.EXTRA_SUBJECT);
        text = text(intent, Intent.EXTRA_TEXT);
        // A link never attaches files.
        files = link == null ? files(intent) : new String[0];
    }

    private static native void nativeOpen(
            String link,
            String[] to,
            String[] cc,
            String[] bcc,
            String subject,
            String text,
            String[] files);

    /** Start a message with what {@code intent} brings, if it brings any. */
    static void open(Intent intent) {
        Incoming incoming = read(intent);
        if (incoming != null) {
            nativeOpen(incoming.link, incoming.to, incoming.cc, incoming.bcc,
                    incoming.subject, incoming.text, incoming.files);
        }
    }

    /** What {@code intent} asks to write, or null when it is about something else. */
    static Incoming read(Intent intent) {
        // Opened again from the list of recent apps, the app gets the intent
        // that once started it. Its message has been opened.
        if (intent == null || intent.getAction() == null
                || (intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) {
            return null;
        }
        switch (intent.getAction()) {
            case Intent.ACTION_VIEW:
            case Intent.ACTION_SENDTO:
                Uri data = intent.getData();
                return data != null && "mailto".equalsIgnoreCase(data.getScheme())
                        ? new Incoming(intent, data.toString())
                        : null;
            case Intent.ACTION_SEND:
            case Intent.ACTION_SEND_MULTIPLE:
                return new Incoming(intent, null);
            default:
                return null;
        }
    }

    private static String[] addresses(Intent intent, String extra) {
        try {
            String[] list = intent.getStringArrayExtra(extra);
            if (list == null) {
                String one = intent.getStringExtra(extra);
                list = one == null ? new String[0] : new String[] {one};
            }
            List<String> addresses = new ArrayList<>();
            for (String address : list) {
                if (address != null) {
                    addresses.add(address);
                }
            }
            return addresses.toArray(new String[0]);
        } catch (RuntimeException error) {
            return unreadable(extra, error);
        }
    }

    private static String text(Intent intent, String extra) {
        try {
            CharSequence one = intent.getCharSequenceExtra(extra);
            if (one != null) {
                return one.toString();
            }
            // ACTION_SEND_MULTIPLE may bring several texts.
            List<CharSequence> several = intent.getCharSequenceArrayListExtra(extra);
            if (several == null) {
                return null;
            }
            StringBuilder joined = new StringBuilder();
            for (CharSequence part : several) {
                if (part != null) {
                    joined.append(joined.length() == 0 ? "" : "\n").append(part);
                }
            }
            return joined.toString();
        } catch (RuntimeException error) {
            unreadable(extra, error);
            return null;
        }
    }

    @SuppressWarnings("deprecation")
    private static String[] files(Intent intent) {
        try {
            // Android 13's own typed getters can fail, as IntentCompat notes.
            List<?> streams;
            if (Intent.ACTION_SEND_MULTIPLE.equals(intent.getAction())) {
                streams = Build.VERSION.SDK_INT >= 34
                        ? intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri.class)
                        : intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM);
            } else {
                Object one = Build.VERSION.SDK_INT >= 34
                        ? intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri.class)
                        : intent.getParcelableExtra(Intent.EXTRA_STREAM);
                streams = one == null ? null : Collections.singletonList(one);
            }
            Set<String> files = new LinkedHashSet<>();
            if (streams != null) {
                // A list from before Android 14 may hold anything.
                for (Object stream : streams) {
                    if (stream instanceof Uri) {
                        files.add(stream.toString());
                    }
                }
            }
            return files.toArray(new String[0]);
        } catch (RuntimeException error) {
            return unreadable(Intent.EXTRA_STREAM, error);
        }
    }

    private static String[] unreadable(String extra, RuntimeException error) {
        Log.w("flectar-mail", "what another app shared can't be read: " + extra
                + ": " + error.getClass().getSimpleName());
        return new String[0];
    }

    /**
     * Whether a shared file may be read: only through a content provider, and
     * never one of this app's own. The ContentResolver would open a path as
     * well, with this app's access to its private files.
     */
    static boolean readable(Context context, Uri file) {
        return ContentResolver.SCHEME_CONTENT.equals(file.getScheme())
                && file.getAuthority() != null
                && !belongsTo(context, file, context.getPackageName());
    }

    static boolean belongsTo(Context context, Uri file, String packageName) {
        // Another profile's files carry its user before the authority.
        String authority = file.getAuthority();
        authority = authority.substring(authority.lastIndexOf('@') + 1);
        ProviderInfo provider = context.getPackageManager().resolveContentProvider(authority, 0);
        return provider != null && packageName.equals(provider.packageName);
    }
}
