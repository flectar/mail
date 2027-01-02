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
import android.text.Spanned;
import android.text.style.StyleSpan;
import android.text.style.URLSpan;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import org.junit.Test;
import org.junit.runner.RunWith;

import java.io.ByteArrayInputStream;
import java.io.InputStream;
import java.util.ArrayList;
import java.util.List;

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
    public void otherAppsTextFieldsGetTheLinesOfThePlainText() {
        String html = "<h2>Packing</h2><p>Bring <strong>all</strong> of <a href=\"https://e.com/\">"
                + "<strong>it</strong></a>.</p><ol><li>1 tent<ul><li><strong>two  maps</strong>"
                + "</li></ul></li><li><strong>2</strong> cups</li></ol><blockquote><div>So?</div>"
                + "</blockquote><table><tbody><tr><td><strong>Item</strong></td><td>Price</td></tr>"
                + "<tr><td>Tent</td><td><strong>12</strong></td></tr></tbody></table>";
        String text = "Packing\n\nBring all of it.\n\n1. 1 tent\n\t\u2022 two  maps\n2. 2 cups\n"
                + "> So?\nItem\tPrice\nTent\t12";
        ClipData.Item item = new ClipData.Item(FormattedClipboard.styled(html, text), html);
        Spanned pasted = (Spanned) item.coerceToStyledText(context);
        assertEquals(text, pasted.toString());
        assertEquals("[Packing, all, it, two  maps, 2, Item, 12]", styled(pasted, StyleSpan.class));
        assertEquals("[it]", styled(pasted, URLSpan.class));
        // The cups, not the number of their line.
        assertEquals(text.indexOf("2 cups"), pasted.getSpanStart(
                pasted.getSpans(text.indexOf("2 cups"), text.length(), StyleSpan.class)[0]));

        // Pictures are in the HTML alone, and so is a line that the text doesn't have.
        html = "<div>one <img src=\"cid:a\"><strong><img src=\"cid:b\"></strong></div>"
                + "<div><strong>another</strong></div><div><strong>two</strong></div>";
        pasted = FormattedClipboard.styled(html, "one\ntwo");
        assertEquals("one\ntwo", pasted.toString());
        assertEquals("[two]", styled(pasted, StyleSpan.class));
    }

    /** What has a style, in the order of the text. */
    private static String styled(Spanned text, Class<?> style) {
        List<String> parts = new ArrayList<>();
        for (int at = 0, next; at < text.length(); at = next) {
            next = text.nextSpanTransition(at, text.length(), style);
            if (text.getSpans(at, next, style).length > 0) {
                parts.add(text.subSequence(at, next).toString());
            }
        }
        return parts.toString();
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
