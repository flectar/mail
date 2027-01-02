package com.flectar.mail;

import android.app.Activity;
import android.content.Context;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.ParcelFileDescriptor;
import android.print.PageRange;
import android.print.PrintAttributes;
import android.print.PrintDocumentAdapter;
import android.print.PrintDocumentInfo;
import android.print.PrintManager;
import android.util.Log;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

/**
 * Prints a message with the system's print window. Rust writes the PDF into a folder only the
 * app can read, for the paper chosen there. Android never asks for two things at once
 * (PrintDocumentAdapter), so each one gets a thread of its own.
 */
final class PrintJob extends PrintDocumentAdapter {
    private static final String TAG = "flectar-mail";
    private static final int CANCELLED = -1;
    /** Points in an inch, and thousandths of an inch, which Android measures paper in. */
    private static final float POINTS = 72f / 1000f;
    /** Room for messages whose tables lie deep in one another. */
    private static final long STACK_BYTES = 8 * 1024 * 1024;
    private static boolean swept;

    private final long id;
    private final String title;
    private final File file;
    /** The paper that the file is written for. */
    private volatile PrintAttributes written;
    private volatile int pages;
    private volatile boolean finished;

    private PrintJob(Context context, long id, String title) {
        this.id = id;
        this.title = title;
        this.file = new File(directory(context), "message-" + id + ".pdf");
    }

    /** The number of pages, or below zero when there is no PDF. */
    private static native int nativeWrite(
            long id, String path, float width, float height, float left, float top, float right,
            float bottom, CancellationSignal signal);

    private static native void nativeFinished(long id);

    static File directory(Context context) {
        return new File(context.getCacheDir(), "print");
    }

    /** Called from Rust. */
    static void show(Activity activity, long id, String title) {
        activity.runOnUiThread(() -> {
            PrintManager manager = (PrintManager) activity.getSystemService(Context.PRINT_SERVICE);
            // Android refuses a job without a name.
            String name = title.trim().isEmpty() ? activity.getApplicationInfo()
                    .loadLabel(activity.getPackageManager()).toString() : title;
            try {
                manager.print(name, new PrintJob(activity, id, name), null);
            } catch (RuntimeException error) {
                // An activity that is closing can't print any more.
                Log.w(TAG, "the print window didn't open", error);
                nativeFinished(id);
            }
        });
    }

    /** Delete what an earlier process left when it was ended. */
    static synchronized void sweep(Context context) {
        if (swept) {
            return;
        }
        swept = true;
        // Listed here, so that it never holds a new file.
        File[] left = directory(context).listFiles();
        if (left != null && left.length > 0) {
            new Thread(() -> {
                for (File file : left) {
                    file.delete();
                }
            }, "flectar-print-sweep").start();
        }
    }

    @Override
    public void onLayout(PrintAttributes before, PrintAttributes now, CancellationSignal signal,
            LayoutResultCallback callback, Bundle extras) {
        new Thread(null, () -> {
            layout(now, signal, callback);
            // The window may close while the PDF is being written.
            if (finished) {
                file.delete();
            }
        }, "flectar-print", STACK_BYTES).start();
    }

    private void layout(PrintAttributes now, CancellationSignal signal,
            LayoutResultCallback callback) {
        boolean changed = !samePaper(written, now);
        if (changed) {
            written = null;
            PrintAttributes.MediaSize size = now.getMediaSize();
            PrintAttributes.Margins edge = now.getMinMargins();
            File folder = file.getParentFile();
            if (size == null || edge == null || !(folder.mkdirs() || folder.isDirectory())) {
                callback.onLayoutFailed(null);
                return;
            }
            int count = nativeWrite(id, file.getPath(), size.getWidthMils() * POINTS,
                    size.getHeightMils() * POINTS, edge(edge.getLeftMils()),
                    edge(edge.getTopMils()), edge(edge.getRightMils()),
                    edge(edge.getBottomMils()), signal);
            if (count == CANCELLED || signal.isCanceled()) {
                callback.onLayoutCancelled();
                return;
            }
            if (count < 1) {
                callback.onLayoutFailed(null);
                return;
            }
            pages = count;
            written = now;
        }
        callback.onLayoutFinished(new PrintDocumentInfo.Builder(title)
                .setContentType(PrintDocumentInfo.CONTENT_TYPE_DOCUMENT)
                .setPageCount(pages)
                .build(), changed);
    }

    /** As much as the printer needs, and a centimeter at least. */
    private static float edge(int mils) {
        return Math.max(mils, 394) * POINTS;
    }

    private static boolean samePaper(PrintAttributes one, PrintAttributes other) {
        return one != null && other.getMediaSize() != null
                && other.getMediaSize().equals(one.getMediaSize())
                && other.getMinMargins() != null
                && other.getMinMargins().equals(one.getMinMargins());
    }

    @Override
    public void onWrite(PageRange[] ranges, ParcelFileDescriptor destination,
            CancellationSignal signal, WriteResultCallback callback) {
        new Thread(() -> {
            // All pages, of which the system takes those it asked for.
            try (InputStream from = new FileInputStream(file);
                    OutputStream to = new FileOutputStream(destination.getFileDescriptor())) {
                byte[] buffer = new byte[64 * 1024];
                for (int read = from.read(buffer); read >= 0; read = from.read(buffer)) {
                    if (signal.isCanceled()) {
                        callback.onWriteCancelled();
                        return;
                    }
                    to.write(buffer, 0, read);
                }
            } catch (IOException error) {
                Log.w(TAG, "the printed pages couldn't be handed over", error);
                callback.onWriteFailed(null);
                return;
            }
            callback.onWriteFinished(new PageRange[] {PageRange.ALL_PAGES});
        }, "flectar-print").start();
    }

    @Override
    public void onFinish() {
        finished = true;
        file.delete();
        nativeFinished(id);
    }
}
