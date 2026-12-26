package com.flectar.mail;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.content.Context;
import android.content.Intent;
import android.content.pm.ProviderInfo;
import android.content.pm.ResolveInfo;
import android.net.Uri;
import android.provider.MediaStore;
import android.text.SpannableString;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import java.io.File;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

import org.junit.Test;
import org.junit.runner.RunWith;

/** What links and other apps bring, read from intents. No window opens. */
@RunWith(AndroidJUnit4.class)
public final class IncomingTest {
    private static final Uri ONE = Uri.parse("content://com.example.files/1");
    private static final Uri TWO = Uri.parse("content://com.example.files/2");
    private static final String[] NONE = new String[0];

    private final Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();

    private static Intent link(String action, String link) {
        return new Intent(action, Uri.parse(link));
    }

    private boolean taken(Intent intent) {
        List<ResolveInfo> found = context.getPackageManager().queryIntentActivities(
                intent.setPackage(context.getPackageName()), 0);
        for (ResolveInfo info : found) {
            assertEquals(FlectarActivity.class.getName(), info.activityInfo.name);
        }
        return !found.isEmpty();
    }

    @Test
    public void androidOffersTheAppForLinksAndSharing() {
        assertTrue(taken(link(Intent.ACTION_VIEW, "mailto:ann@example.com")
                .addCategory(Intent.CATEGORY_BROWSABLE)));
        assertTrue(taken(link(Intent.ACTION_SENDTO, "mailto:")));
        for (String type : new String[] {"text/plain", "image/png", "application/pdf", "*/*"}) {
            assertTrue(type, taken(new Intent(Intent.ACTION_SEND).setType(type)));
            assertTrue(type, taken(new Intent(Intent.ACTION_SEND_MULTIPLE).setType(type)));
        }
        // The Microsoft sign-in still comes back to the app.
        assertTrue(taken(link(Intent.ACTION_VIEW, "msauth://com.flectar.mail/abc?code=1")
                .addCategory(Intent.CATEGORY_BROWSABLE)));
        assertFalse(taken(link(Intent.ACTION_VIEW, "https://example.com/")));
        // A web page can open a link, never share.
        assertFalse(taken(new Intent(Intent.ACTION_SEND).setType("text/plain")
                .addCategory(Intent.CATEGORY_BROWSABLE)));
    }

    @Test
    public void linksBringTheirAddressAndTheExtrasButNoFiles() {
        String address = "mailto:ann@example.com?subject=Lunch%20%26%20tea";
        for (String action : new String[] {Intent.ACTION_VIEW, Intent.ACTION_SENDTO}) {
            Incoming incoming = Incoming.read(link(action, address)
                    .putExtra(Intent.EXTRA_CC, new String[] {"bo@example.com", null})
                    .putExtra(Intent.EXTRA_BCC, "cy@example.com")
                    .putExtra(Intent.EXTRA_TEXT, "Hello")
                    .putExtra(Intent.EXTRA_STREAM, ONE));
            assertEquals(address, incoming.link);
            assertArrayEquals(NONE, incoming.to);
            assertArrayEquals(new String[] {"bo@example.com"}, incoming.cc);
            assertArrayEquals(new String[] {"cy@example.com"}, incoming.bcc);
            assertNull(incoming.subject);
            assertEquals("Hello", incoming.text);
            assertArrayEquals(NONE, incoming.files);
        }
        assertEquals("MAILTO:ann@example.com",
                Incoming.read(link(Intent.ACTION_VIEW, "MAILTO:ann@example.com")).link);
    }

    @Test
    public void sharingBringsTextAndFiles() {
        Incoming one = Incoming.read(new Intent(Intent.ACTION_SEND).setType("image/png")
                .putExtra(Intent.EXTRA_EMAIL, new String[] {"ann@example.com"})
                .putExtra(Intent.EXTRA_SUBJECT, "Lunch")
                .putExtra(Intent.EXTRA_TEXT, new SpannableString("Hello"))
                .putExtra(Intent.EXTRA_STREAM, ONE));
        assertNull(one.link);
        assertArrayEquals(new String[] {"ann@example.com"}, one.to);
        assertEquals("Lunch", one.subject);
        assertEquals("Hello", one.text);
        assertArrayEquals(new String[] {ONE.toString()}, one.files);

        Incoming several = Incoming.read(new Intent(Intent.ACTION_SEND_MULTIPLE).setType("*/*")
                .putCharSequenceArrayListExtra(Intent.EXTRA_TEXT,
                        new ArrayList<>(Arrays.asList("Hello", null, "again")))
                .putParcelableArrayListExtra(Intent.EXTRA_STREAM,
                        new ArrayList<>(Arrays.asList(ONE, TWO, ONE))));
        assertEquals("Hello\nagain", several.text);
        assertArrayEquals("each file once",
                new String[] {ONE.toString(), TWO.toString()}, several.files);
    }

    @Test
    public void extrasOfAnotherKindAreLeftOut() {
        Incoming incoming = Incoming.read(new Intent(Intent.ACTION_SEND).setType("*/*")
                .putExtra(Intent.EXTRA_EMAIL, 7)
                .putExtra(Intent.EXTRA_SUBJECT, ONE)
                .putExtra(Intent.EXTRA_TEXT, "Hello")
                .putExtra(Intent.EXTRA_STREAM, "content://com.example.files/1"));
        assertArrayEquals(NONE, incoming.to);
        assertNull(incoming.subject);
        assertEquals("Hello", incoming.text);
        assertArrayEquals(NONE, incoming.files);
    }

    @Test
    public void otherIntentsStartNoMessage() {
        assertNull(Incoming.read(null));
        assertNull(Incoming.read(new Intent()));
        assertNull(Incoming.read(new Intent(Intent.ACTION_MAIN)));
        assertNull(Incoming.read(new Intent(Intent.ACTION_VIEW)));
        assertNull(Incoming.read(link(Intent.ACTION_VIEW, "msauth://com.flectar.mail/abc?code=1")));
        assertNull(Incoming.read(link(Intent.ACTION_SENDTO, "smsto:123")));
    }

    @Test
    public void theListOfRecentAppsOpensNothingAgain() {
        Intent intent = link(Intent.ACTION_VIEW, "mailto:ann@example.com")
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        assertFalse(FlectarActivity.isFromRecentApps(intent));
        intent.addFlags(Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY);
        assertTrue(FlectarActivity.isFromRecentApps(intent));
    }

    @Test
    public void onlyOtherAppsContentIsRead() throws Exception {
        assertTrue(Incoming.readable(context, ONE));
        File own = File.createTempFile("own", ".txt", context.getCacheDir());
        try {
            for (String refused : new String[] {
                    Uri.fromFile(own).toString(),
                    "FILE://" + own,
                    own.toString(),
                    "android.resource://" + context.getPackageName() + "/raw/any",
                    "content:" + own,
                    "https://example.com/a.png",
                    ""}) {
                assertFalse(refused, Incoming.readable(context, Uri.parse(refused)));
            }
        } finally {
            assertTrue(own.delete());
        }
    }

    @Test
    public void aProvidersOwnerIsFoundAlsoInAnotherProfile() {
        ProviderInfo media = context.getPackageManager()
                .resolveContentProvider(MediaStore.AUTHORITY, 0);
        for (String address : new String[] {"content://media/1", "content://10@media/1"}) {
            Uri file = Uri.parse(address);
            assertTrue(address, Incoming.belongsTo(context, file, media.packageName));
            assertFalse(address, Incoming.belongsTo(context, file, context.getPackageName()));
        }
        assertFalse(Incoming.belongsTo(context, ONE, context.getPackageName()));
    }

    @Test
    public void nativeCallbackResolves() throws Throwable {
        // The message waits for a window this test never starts.
        Method open = Incoming.class.getDeclaredMethod("nativeOpen", String.class,
                String[].class, String[].class, String[].class,
                String.class, String.class, String[].class);
        open.setAccessible(true);
        try {
            open.invoke(null, null, NONE, NONE, NONE, "Lunch", null, new String[] {ONE.toString()});
        } catch (InvocationTargetException error) {
            throw error.getCause();
        }
    }
}
