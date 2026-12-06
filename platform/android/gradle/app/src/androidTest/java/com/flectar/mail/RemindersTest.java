package com.flectar.mail;

import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;

import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * The alarm that starts the app for the next reminder, and the reminders'
 * entry points into Rust without the activity.
 */
@RunWith(AndroidJUnit4.class)
public final class RemindersTest {
    private final Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();

    @After
    public void cancel() {
        Reminders.wake(context, 0);
    }

    /** The alarm's PendingIntent while one is set, otherwise null. */
    private PendingIntent alarm() {
        return PendingIntent.getBroadcast(
                context,
                0,
                new Intent(context, ReminderReceiver.class),
                PendingIntent.FLAG_NO_CREATE | PendingIntent.FLAG_IMMUTABLE);
    }

    private static Object invoke(Class<?> owner, String name, Class<?>[] types, Object... args)
            throws Throwable {
        Method method = owner.getDeclaredMethod(name, types);
        method.setAccessible(true);
        try {
            return method.invoke(null, args);
        } catch (InvocationTargetException error) {
            throw error.getCause();
        }
    }

    @Test
    public void theAlarmIsSetForTheNextReminderAndCancelledWithoutOne() {
        Reminders.wake(context, System.currentTimeMillis() + 3_600_000L);
        assertNotNull(alarm());
        // A later reminder replaces it.
        Reminders.wake(context, System.currentTimeMillis() + 7_200_000L);
        assertNotNull(alarm());
        Reminders.wake(context, 0);
        assertNull(alarm());
    }

    /**
     * What the alarm and a restart run, in a process without the activity:
     * Rust opens the mail store from the Application, looks, and sets the
     * alarm again. Without a calendar nothing reminds, so no alarm stays.
     */
    @Test
    public void remindingWithoutCalendarsLeavesNoAlarm() throws Throwable {
        Reminders.wake(context, System.currentTimeMillis() + 3_600_000L);
        invoke(ReminderReceiver.class, "nativeRemind", new Class<?>[] {Context.class}, context);
        assertNull(alarm());
    }

    /**
     * Only a reminder's Join opens a meeting. These never open the mail
     * store: answering a reminder there would make a calendar, and the
     * alarm would then stay.
     */
    @Test
    public void onlyAJoinFromAReminderOpensAMeeting() throws Throwable {
        Class<?>[] types = {Context.class, String.class};
        assertNull(invoke(JoinActivity.class, "nativeJoin", types, context,
                "flectar-mail-notification:1;dismiss;1;;;8;0;1764068400000"));
        assertNull(invoke(JoinActivity.class, "nativeJoin", types, context,
                "flectar-mail-notification:1;join;1;7;42"));
        assertNull(invoke(JoinActivity.class, "nativeJoin", types, context, "mailto:a@example.com"));
    }
}
