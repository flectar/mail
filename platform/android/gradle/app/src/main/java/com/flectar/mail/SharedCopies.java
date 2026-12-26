package com.flectar.mail;

import android.content.ContentResolver;
import android.content.Context;
import android.database.Cursor;
import android.net.Uri;
import android.os.SystemClock;
import android.provider.OpenableColumns;
import android.util.Log;
import android.webkit.MimeTypeMap;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.List;
import java.util.UUID;

/**
 * Copies files that another app shared. That app decides what comes and how
 * fast, so a file that can't be read or doesn't fit on the device is left
 * out, and copying ends when nothing has come for a while.
 */
final class SharedCopies {
    /** Who asked for the copies. Called from the threads that copy. */
    interface Request {
        boolean active();

        /** Called once, with the copies that are complete. They're the caller's from here. */
        void done(List<String> paths, List<String> names, String error);
    }

    private static final String TAG = "flectar-mail";
    /** How long the other app may bring nothing. */
    static final long PATIENCE_MS = 120_000;
    /** Copies never take the free space below this. */
    static final long FREE_SPACE_RESERVE = 64L * 1024 * 1024;
    private static final long FREE_SPACE_CHECK = 16L * 1024 * 1024;
    private static final long WATCH_MS = 500;

    private final ContentResolver resolver;
    private final File directory;
    private final List<Uri> files;
    private final long patience;
    private final Request request;

    private volatile long lastProgress = SystemClock.uptimeMillis();
    private volatile boolean ended;
    // These change only under the lock, and not after the end.
    private final List<String> paths = new ArrayList<>();
    private final List<String> names = new ArrayList<>();
    private boolean noSpace;
    /** The copy being made. */
    private File unfinished;

    private SharedCopies(Context context, List<Uri> files, long patience, Request request) {
        this.resolver = context.getContentResolver();
        this.directory = directory(context);
        this.files = files;
        this.patience = patience;
        this.request = request;
    }

    static File directory(Context context) {
        return new File(context.getCacheDir(), "file-imports");
    }

    /** Copy {@code files}, whose addresses {@link Incoming#readable} allowed. */
    static void start(Context context, List<Uri> files, long patience, Request request) {
        SharedCopies copies = new SharedCopies(context, files, patience, request);
        Thread copying = new Thread(copies::copyAll, "flectar-shared");
        copying.start();
        new Thread(() -> copies.watch(copying), "flectar-shared-watch").start();
    }

    static boolean swept;

    /**
     * Delete the copies that an earlier process left when it was ended. Called
     * before this process makes any.
     */
    static synchronized void sweep(Context context) {
        if (swept) {
            return;
        }
        swept = true;
        // Listed here, so that it never holds a new copy.
        File[] left = directory(context).listFiles();
        if (left != null && left.length > 0) {
            new Thread(() -> {
                for (File file : left) {
                    file.delete();
                }
            }, "flectar-sweep").start();
        }
    }

    /**
     * Ends the copying when the message is gone, or when nothing has come for
     * too long. A call into another app can't be interrupted, so the thread
     * that copies may stay in one until that app answers or ends.
     */
    private void watch(Thread copying) {
        try {
            copying.join(WATCH_MS);
            while (copying.isAlive() && !ended) {
                if (!request.active()) {
                    end();
                } else if (SystemClock.uptimeMillis() - lastProgress >= patience) {
                    Log.w(TAG, "a shared file stopped coming");
                    end();
                }
                copying.join(WATCH_MS);
            }
        } catch (InterruptedException error) {
            Thread.currentThread().interrupt();
        }
    }

    private void copyAll() {
        if (directory.mkdirs() || directory.isDirectory()) {
            for (Uri file : files) {
                if (ended) {
                    return;
                }
                copy(file);
            }
        }
        end();
    }

    private void end() {
        String error;
        synchronized (this) {
            if (ended) {
                return;
            }
            ended = true;
            if (unfinished != null) {
                unfinished.delete();
            }
            error = paths.isEmpty() && noSpace
                    ? "There is not enough free space on this device."
                    : "";
        }
        request.done(paths, names, error);
    }

    /** Whether the copy was in time to be handed over. */
    private synchronized boolean add(File copy, String name) {
        if (ended) {
            return false;
        }
        unfinished = null;
        paths.add(copy.getAbsolutePath());
        names.add(name);
        return true;
    }

    private void copy(Uri file) {
        lastProgress = SystemClock.uptimeMillis();
        // The other app's name never names a file here.
        File copy = new File(directory, UUID.randomUUID().toString());
        synchronized (this) {
            unfinished = copy;
        }
        boolean added = false;
        try {
            String name = fileName(resolver, file);
            if (!fits(reportedSize(file))) {
                throw new NoSpace();
            }
            try (InputStream in = resolver.openInputStream(file)) {
                if (in == null) {
                    throw new IOException("no stream");
                }
                try (OutputStream out = new FileOutputStream(copy)) {
                    copy(in, out);
                }
            }
            added = add(copy, name);
        } catch (NoSpace error) {
            Log.w(TAG, "a shared file doesn't fit on the device");
            synchronized (this) {
                noSpace = true;
            }
        } catch (IOException | RuntimeException error) {
            Log.w(TAG, "a shared file can't be read: " + error.getClass().getSimpleName());
        } finally {
            if (!added) {
                copy.delete();
            }
        }
    }

    private void copy(InputStream in, OutputStream out) throws IOException {
        byte[] buffer = new byte[65536];
        long unchecked = 0;
        int count;
        while ((count = in.read(buffer)) != -1) {
            if (ended) {
                throw new IOException("ended");
            }
            lastProgress = SystemClock.uptimeMillis();
            out.write(buffer, 0, count);
            // The other app may report no size, or a wrong one.
            unchecked += count;
            if (unchecked >= FREE_SPACE_CHECK) {
                unchecked = 0;
                if (!fits(0)) {
                    throw new NoSpace();
                }
            }
        }
    }

    private static final class NoSpace extends IOException {}

    private boolean fits(long size) {
        return size <= directory.getUsableSpace() - FREE_SPACE_RESERVE;
    }

    /** The size the other app reports, or 0 when it reports none. */
    private long reportedSize(Uri file) {
        try (Cursor cursor = resolver.query(
                file, new String[] {OpenableColumns.SIZE}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst() && !cursor.isNull(0)) {
                return Math.max(0, cursor.getLong(0));
            }
        } catch (RuntimeException ignored) {
            // The free space is checked while copying as well.
        }
        return 0;
    }

    /**
     * The name the other app reports, or else the last segment of the address,
     * as OpenableColumns says. One without an ending gets its type's, which
     * the recipient's system needs to open it.
     */
    static String fileName(ContentResolver resolver, Uri file) {
        String name = null;
        try (Cursor cursor = resolver.query(
                file, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) {
                name = cursor.getString(0);
            }
        } catch (RuntimeException ignored) {
            // As when it reports none.
        }
        if (name == null || name.isEmpty()) {
            // A segment may hold a whole path, with its slashes encoded.
            String segment = file.getLastPathSegment();
            name = segment == null ? "" : segment.substring(segment.lastIndexOf('/') + 1);
        }
        if (name.isEmpty() || name.indexOf('.') >= 0) {
            return name;
        }
        String ending = ending(resolver, file);
        return ending == null ? name : name + "." + ending;
    }

    private static String ending(ContentResolver resolver, Uri file) {
        try {
            String type = resolver.getType(file);
            // This one says that the other app doesn't know.
            return type == null || type.startsWith("application/octet-stream")
                    ? null
                    : MimeTypeMap.getSingleton()
                            .getExtensionFromMimeType(type.split(";", 2)[0].trim());
        } catch (RuntimeException error) {
            return null;
        }
    }
}
