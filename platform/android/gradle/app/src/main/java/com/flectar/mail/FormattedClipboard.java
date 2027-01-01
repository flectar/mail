package com.flectar.mail;

import android.annotation.TargetApi;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.ContentResolver;
import android.content.Context;
import android.content.pm.ProviderInfo;
import android.graphics.Bitmap;
import android.graphics.ImageDecoder;
import android.net.Uri;
import android.os.Build;
import android.text.Html;
import android.text.SpannableString;
import android.text.Spanned;
import android.text.TextUtils;
import android.text.style.CharacterStyle;
import android.text.style.ParagraphStyle;
import android.util.Log;
import android.util.Size;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.Arrays;
import java.util.List;

/**
 * What the clipboard holds beside the plain text that Slint copies and pastes:
 * text with its formatting, and pictures. Called from Rust.
 */
final class FormattedClipboard {
    private static final String TAG = "flectar-mail";

    /** The kinds of picture that the composer puts into a message as they are. */
    private static final List<String> TAKEN =
            Arrays.asList("image/png", "image/jpeg", "image/gif", "image/webp");

    /** A message carries no more than this. */
    private static final int MOST_BYTES = 25 * 1024 * 1024;

    /** What a photo in another format is made smaller to, across or down. */
    private static final int LONGEST_SIDE = 4096;

    /** What stands for a picture in a text made from HTML. */
    private static final char PICTURE = '\uFFFC';

    private FormattedClipboard() { }

    /** The clipboard's text as HTML, or null when it has no formatting. */
    static String html(Context context) {
        try {
            ClipData.Item item = item(context, "text/*");
            return item == null ? null : html(item);
        } catch (RuntimeException error) {
            Log.w(TAG, "could not read the clipboard's formatting", error);
            return null;
        }
    }

    /** The picture on the clipboard as a file, or null when there is none. */
    static byte[] picture(Context context) {
        try {
            ClipData.Item item = item(context, "image/*");
            Uri uri = item == null ? null : item.getUri();
            return uri == null ? null : picture(context, uri);
        } catch (IOException | RuntimeException | OutOfMemoryError error) {
            Log.w(TAG, "could not read the clipboard's picture", error);
            return null;
        }
    }

    /**
     * Copies text together with its formatting, for each app to take what it
     * can. False when it is more than Android passes between apps.
     */
    static boolean setHtml(Context context, String html, String text) {
        try {
            context.getSystemService(ClipboardManager.class)
                    .setPrimaryClip(ClipData.newHtmlText(null, styled(html, text), html));
            return true;
        } catch (RuntimeException error) {
            Log.w(TAG, "could not copy the formatting", error);
            return false;
        }
    }

    /**
     * The text with the styles that its HTML gives the letters. Android's text
     * fields take such a text as it is. Out of HTML they would make one of
     * their own, with an empty line after each line, no numbers in lists and
     * the cells of a table run together.
     */
    static Spanned styled(String html, String text) {
        SpannableString styled = new SpannableString(text);
        Spanned source = Html.fromHtml(html, Html.FROM_HTML_MODE_COMPACT);
        int[] places = places(source, text);
        for (CharacterStyle style : source.getSpans(0, source.length(), CharacterStyle.class)) {
            int start = source.getSpanStart(style);
            int end = source.getSpanEnd(style);
            while (start < end && places[start] < 0) {
                start++;
            }
            while (start < end && places[end - 1] < 0) {
                end--;
            }
            if (start < end) {
                styled.setSpan(style, places[start], places[end - 1] + 1,
                        Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
            }
        }
        return styled;
    }

    /**
     * Where the letters of one text stand in another, which can have more
     * before a line, such as the number of an item. -1 for spaces, which the
     * two can have in different places, and for a line that isn't there.
     */
    private static int[] places(CharSequence from, CharSequence in) {
        int[] places = new int[from.length()];
        Arrays.fill(places, -1);
        int[] placesIn = new int[in.length()];
        StringBuilder all = letters(in, 0, in.length(), placesIn);
        int[] placesFrom = new int[from.length()];
        int next = 0;
        for (int start = 0, end; start < from.length(); start = end + 1) {
            end = TextUtils.indexOf(from, '\n', start);
            end = end < 0 ? from.length() : end;
            StringBuilder line = letters(from, start, end, placesFrom);
            int found = all.indexOf(line.toString(), next);
            if (found >= 0) {
                for (int i = 0; i < line.length(); i++) {
                    places[placesFrom[i]] = placesIn[found + i];
                }
                next = found + line.length();
            }
        }
        return places;
    }

    /** A part of a text without its spaces and pictures, and where each letter stands. */
    private static StringBuilder letters(CharSequence text, int start, int end, int[] places) {
        StringBuilder letters = new StringBuilder();
        for (int i = start; i < end; i++) {
            char letter = text.charAt(i);
            if (letter != PICTURE && !Character.isWhitespace(letter)
                    && !Character.isSpaceChar(letter)) {
                places[letters.length()] = i;
                letters.append(letter);
            }
        }
        return letters;
    }

    /**
     * What was copied, if it is of a kind. Android tells the user when an app
     * reads what another one copied, but not when it asks for the kind.
     */
    private static ClipData.Item item(Context context, String kind) {
        ClipboardManager clipboard = context.getSystemService(ClipboardManager.class);
        ClipDescription description = clipboard.getPrimaryClipDescription();
        if (description == null || !description.hasMimeType(kind)) {
            return null;
        }
        ClipData clip = clipboard.getPrimaryClip();
        return clip == null || clip.getItemCount() == 0 ? null : clip.getItemAt(0);
    }

    static String html(ClipData.Item item) {
        String html = item.getHtmlText();
        if (html != null && !html.isEmpty()) {
            return html;
        }
        // Android's own text fields copy the styles of a text, and no HTML.
        CharSequence text = item.getText();
        return text instanceof Spanned && isStyled((Spanned) text)
                ? Html.toHtml((Spanned) text, Html.TO_HTML_PARAGRAPH_LINES_CONSECUTIVE)
                : null;
    }

    private static boolean isStyled(Spanned text) {
        return text.nextSpanTransition(-1, text.length(), CharacterStyle.class) < text.length()
                || text.nextSpanTransition(-1, text.length(), ParagraphStyle.class) < text.length();
    }

    static byte[] picture(Context context, Uri uri) throws IOException {
        if (!isAnotherApps(context, uri)) {
            return null;
        }
        if (TAKEN.contains(context.getContentResolver().getType(uri))) {
            return file(context, uri);
        }
        return Build.VERSION.SDK_INT >= 28 ? jpeg(context, uri) : null;
    }

    /**
     * Whether an address leads to a file of another app. One that leads to
     * this app's own could be a trap: an app copies it for the user to send a
     * private file along.
     */
    static boolean isAnotherApps(Context context, Uri uri) {
        String authority = uri.getAuthority();
        if (!ContentResolver.SCHEME_CONTENT.equals(uri.getScheme()) || authority == null) {
            return false;
        }
        // A user of the phone can stand before it, as in 10@media.
        authority = authority.substring(authority.lastIndexOf('@') + 1);
        ProviderInfo provider =
                context.getPackageManager().resolveContentProvider(authority, 0);
        return provider == null || !context.getPackageName().equals(provider.packageName);
    }

    private static byte[] file(Context context, Uri uri) throws IOException {
        try (InputStream in = context.getContentResolver().openInputStream(uri)) {
            return in == null ? null : file(in);
        }
    }

    /** All of it, or of a file that is too large just enough for the app to say so. */
    static byte[] file(InputStream in) throws IOException {
        ByteArrayOutputStream file = new ByteArrayOutputStream();
        byte[] buffer = new byte[65536];
        for (int count; file.size() <= MOST_BYTES && (count = in.read(buffer)) != -1; ) {
            file.write(buffer, 0, count);
        }
        return file.toByteArray();
    }

    /** Any other picture that Android knows, such as a photo in HEIC. */
    @TargetApi(28)
    private static byte[] jpeg(Context context, Uri uri) throws IOException {
        ImageDecoder.Source source =
                ImageDecoder.createSource(context.getContentResolver(), uri);
        Bitmap picture = ImageDecoder.decodeBitmap(source, (decoder, info, from) -> {
            // Its pixels have to be in the app's memory to be written.
            decoder.setAllocator(ImageDecoder.ALLOCATOR_SOFTWARE);
            Size size = info.getSize();
            int longest = Math.max(size.getWidth(), size.getHeight());
            if (longest > LONGEST_SIDE) {
                float part = (float) LONGEST_SIDE / longest;
                decoder.setTargetSize(
                        Math.max(1, Math.round(size.getWidth() * part)),
                        Math.max(1, Math.round(size.getHeight() * part)));
            }
        });
        ByteArrayOutputStream file = new ByteArrayOutputStream();
        picture.compress(Bitmap.CompressFormat.JPEG, 90, file);
        return file.toByteArray();
    }
}
