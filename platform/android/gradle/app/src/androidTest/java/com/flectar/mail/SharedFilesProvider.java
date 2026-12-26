package com.flectar.mail;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;

import java.io.FileNotFoundException;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;

/**
 * The files of another app, in the process of the test app. What each does is
 * the last part of its address.
 */
public final class SharedFilesProvider extends ContentProvider {
    static final String AUTHORITY = "com.flectar.mail.test.files";
    static final String CONTENT = "hello";

    /** Kept open, so that their readers wait for more. */
    private static final List<ParcelFileDescriptor> OPEN = new ArrayList<>();

    static Uri file(String name) {
        return new Uri.Builder().scheme("content").authority(AUTHORITY).appendPath(name).build();
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        String name = uri.getLastPathSegment();
        if (name.startsWith("fails")) {
            throw new FileNotFoundException(name);
        }
        try {
            ParcelFileDescriptor[] pipe = ParcelFileDescriptor.createPipe();
            byte[] content = CONTENT.getBytes(StandardCharsets.UTF_8);
            if (name.startsWith("stops")) {
                android.system.Os.write(pipe[1].getFileDescriptor(), content, 0, content.length);
                synchronized (OPEN) {
                    OPEN.add(pipe[1]);
                }
            } else {
                try (ParcelFileDescriptor.AutoCloseOutputStream out =
                        new ParcelFileDescriptor.AutoCloseOutputStream(pipe[1])) {
                    out.write(content);
                }
            }
            return pipe[0];
        } catch (IOException | android.system.ErrnoException error) {
            throw new FileNotFoundException(error.toString());
        }
    }

    @Override
    public Cursor query(Uri uri, String[] columns, String selection, String[] arguments,
            String order) {
        String name = uri.getLastPathSegment();
        if (name.contains("unnamed")) {
            return null;
        }
        MatrixCursor cursor = new MatrixCursor(columns);
        MatrixCursor.RowBuilder row = cursor.newRow();
        for (String column : columns) {
            if (OpenableColumns.DISPLAY_NAME.equals(column)) {
                row.add(name);
            } else if (OpenableColumns.SIZE.equals(column)) {
                row.add(name.startsWith("huge") ? Long.MAX_VALUE : CONTENT.length());
            } else {
                row.add(null);
            }
        }
        return cursor;
    }

    @Override
    public String getType(Uri uri) {
        String name = uri.getLastPathSegment();
        return name.endsWith("photo") ? "image/jpeg" : "application/octet-stream";
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        return null;
    }

    @Override
    public int delete(Uri uri, String selection, String[] arguments) {
        return 0;
    }

    @Override
    public int update(Uri uri, ContentValues values, String selection, String[] arguments) {
        return 0;
    }
}
