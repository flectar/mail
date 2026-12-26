package com.flectar.mail;

import static org.junit.Assert.assertEquals;

import androidx.test.ext.junit.runners.AndroidJUnit4;

import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Modifier;
import java.util.HashSet;
import java.util.Set;

import org.junit.Test;
import org.junit.runner.RunWith;

/** Exercises ART's JNI lookup against the packaged Rust library, without an account. */
@RunWith(AndroidJUnit4.class)
public final class NativeCallbacksTest {
    // No Activity is launched: no mailbox, renderer or OAuth session is started.
    // An unknown request is safely ignored by the Rust callbacks. In particular,
    // do NOT load the library in this test: FlectarApplication loads it for
    // every class as the process starts, FlectarActivity asks it to where it
    // didn't, and a load here would conceal that neither did.
    private static final long UNKNOWN_REQUEST = -1;

    private static Object invoke(String name, Class<?>[] types, Object... args)
            throws Throwable {
        Method method = FlectarActivity.class.getDeclaredMethod(name, types);
        method.setAccessible(true);
        try {
            return method.invoke(null, args);
        } catch (InvocationTargetException error) {
            throw error.getCause();
        }
    }

    @Test
    public void googleResultsResolve() throws Throwable {
        Class<?>[] types = {long.class, String.class, long.class, String.class};
        invoke("nativeGoogleAuthorizationResult", types,
                UNKNOWN_REQUEST, "test-token", 3600L, "");
        invoke("nativeGoogleAuthorizationResult", types,
                UNKNOWN_REQUEST, "", 0L, "authorization cancelled");
        invoke("nativeGoogleAuthorizationResult", types,
                UNKNOWN_REQUEST, "", 0L, "test authorization failure");
        invoke("nativeGoogleAuthorizationResult", types,
                UNKNOWN_REQUEST, "", 0L, "needs_reauth:consent is required");
    }

    @Test
    public void microsoftRedirectResolves() throws Throwable {
        invoke("nativeMicrosoftRedirect", new Class<?>[]{String.class},
                "msauth://com.flectar.mail/test?error=access_denied");
    }

    @Test
    public void documentCallbacksResolve() throws Throwable {
        assertEquals(Boolean.FALSE, invoke("nativeDocumentRequestActive",
                new Class<?>[]{long.class}, UNKNOWN_REQUEST));
        invoke("nativeDocumentResult",
                new Class<?>[]{long.class, String.class, String.class, String.class},
                UNKNOWN_REQUEST, "", "", "");
        invoke("nativeDocumentsResult",
                new Class<?>[]{long.class, String[].class, String[].class, String.class},
                UNKNOWN_REQUEST, new String[0], new String[0], "");
    }

    @Test
    public void pdfLifecycleCallbackResolves() throws Throwable {
        invoke("nativeSuspendPdfPreview", new Class<?>[]{});
    }

    @Test
    public void trimMemoryCallbackResolves() throws Throwable {
        // TRIM_MEMORY_RUNNING_MODERATE (5) asks for nothing, so the callback
        // only maps the level and never reaches the UI event loop.
        invoke("nativeTrimMemory", new Class<?>[]{int.class, int.class}, 5, 34);
    }

    @Test
    public void activityLifecycleCallbacksResolve() throws Throwable {
        // Without the window there is no mail store to tell; nothing waits.
        invoke("nativeResumed", new Class<?>[]{});
        invoke("nativePaused", new Class<?>[]{});
    }

    @Test
    public void notificationCallbacksResolve() throws Throwable {
        // A tap waits for a window this test never starts, and a request
        // that isn't a notification's is ignored.
        invoke("nativeNotificationOpened", new Class<?>[]{String.class},
                "flectar-mail-notification:1;open;1;7;42");
        invoke("nativeNotificationOpened", new Class<?>[]{String.class}, "unknown");
        invoke("nativeNotificationPermissionAnswered", new Class<?>[]{});
        // Google's answer to a request made without the activity, which
        // FlectarApplication has loaded the library for as well.
        Method result = GoogleAuthorization.class.getDeclaredMethod(
                "nativeResult", long.class, String.class, long.class, String.class);
        result.setAccessible(true);
        try {
            result.invoke(null, UNKNOWN_REQUEST, "", 0L, "test authorization failure");
        } catch (InvocationTargetException error) {
            throw error.getCause();
        }
    }

    @Test
    public void qrScanResultsResolve() throws Throwable {
        invoke("nativeNotificationPermissionAnswered", new Class<?>[]{});
        // The scanner's answer with no scan waiting, which Rust ignores.
        Method result = QrScanner.class.getDeclaredMethod(
                "nativeResult", String.class, String.class);
        result.setAccessible(true);
        try {
            result.invoke(null, null, null);
        } catch (InvocationTargetException error) {
            throw error.getCause();
        }
    }

    @Test
    public void networkChangesResolve() throws Throwable {
        // No window follows the network, so Rust ignores what Android tells.
        Method changed = NetworkWatch.class.getDeclaredMethod(
                "nativeChanged", boolean.class, boolean.class, long.class);
        changed.setAccessible(true);
        try {
            changed.invoke(null, true, false, 1L);
            changed.invoke(null, false, false, 0L);
        } catch (InvocationTargetException error) {
            throw error.getCause();
        }
    }

    @Test
    public void everyNativeDeclarationHasACallbackTest() {
        Set<String> declarations = new HashSet<>();
        for (Method method : FlectarActivity.class.getDeclaredMethods()) {
            if (Modifier.isNative(method.getModifiers())) {
                declarations.add(method.getName());
            }
        }
        Set<String> tested = new HashSet<>();
        tested.add("nativeGoogleAuthorizationResult");
        tested.add("nativeMicrosoftRedirect");
        tested.add("nativeDocumentRequestActive");
        tested.add("nativeDocumentResult");
        tested.add("nativeDocumentsResult");
        tested.add("nativeSuspendPdfPreview");
        tested.add("nativeTrimMemory");
        tested.add("nativeResumed");
        tested.add("nativePaused");
        tested.add("nativeNotificationOpened");
        tested.add("nativeNotificationPermissionAnswered");
        assertEquals("Add a JNI invocation test when adding a native callback", tested, declarations);
    }
}
