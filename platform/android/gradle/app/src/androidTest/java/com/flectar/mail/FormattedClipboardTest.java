package com.flectar.mail;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.content.ClipData;
import android.content.Context;
import android.content.ContextWrapper;
import android.graphics.Typeface;
import android.net.Uri;
import android.text.SpannableString;
import android.text.style.StyleSpan;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import org.junit.Test;
import org.junit.runner.RunWith;

import java.io.ByteArrayInputStream;
import java.io.InputStream;

@RunWith(AndroidJUnit4.class)
public final class FormattedClipboardTest {
    private final Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();
    private final Uri photo = Uri.parse("content://media/external/images/media/1");

    @Test
    public void formattingComesFromHtmlOrFromStyles() {
        assertEquals("<b>one</b>", FormattedClipboard.html(new ClipData.Item("one", "<b>one</b>")));

        // As Android's own text fields copy it.
        SpannableString text = new SpannableString("one two");
        assertNull(FormattedClipboard.html(new ClipData.Item(text)));
        text.setSpan(new StyleSpan(Typeface.BOLD), 4, 7, 0);
        String html = FormattedClipboard.html(new ClipData.Item(text));
        assertTrue(html, html.contains("one <b>two</b>"));

        assertNull(FormattedClipboard.html(new ClipData.Item("plain")));
        assertNull(FormattedClipboard.html(new ClipData.Item(photo)));
    }

    @Test
    public void picturesComeOnlyFromOtherApps() throws Exception {
        assertTrue(FormattedClipboard.isAnotherApps(context, photo));

        // The app that keeps the photos, asked to paste one of its own files.
        String gallery =
                context.getPackageManager().resolveContentProvider("media", 0).packageName;
        Context own = new ContextWrapper(context) {
            @Override
            public String getPackageName() {
                return gallery;
            }
        };
        assertFalse(FormattedClipboard.isAnotherApps(own, photo));
        assertFalse(FormattedClipboard.isAnotherApps(
                own, Uri.parse("content://0@media/external/images/media/1")));

        Uri file = Uri.fromFile(context.getFileStreamPath("private.png"));
        assertFalse(FormattedClipboard.isAnotherApps(context, file));
        assertNull(FormattedClipboard.picture(context, file));
        assertNull(FormattedClipboard.picture(own, photo));
    }

    @Test
    public void aLargePictureIsReadUntilTheAppCanRefuseIt() throws Exception {
        int most = 25 * 1024 * 1024;
        assertEquals(most, FormattedClipboard.file(ofSize(most)).length);
        int read = FormattedClipboard.file(ofSize(2 * most)).length;
        assertTrue(read + " bytes", read > most && read < most + most / 10);
    }

    private static InputStream ofSize(int size) {
        return new ByteArrayInputStream(new byte[size]);
    }
}
