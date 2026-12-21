package com.flectar.mail;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import android.Manifest;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.net.Uri;
import android.os.Build;
import android.os.SystemClock;
import android.service.notification.StatusBarNotification;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import org.junit.After;
import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * Lays out new-mail notifications and reminders before events, and leads
 * their taps and buttons back.
 */
@RunWith(AndroidJUnit4.class)
public final class NotificationsTest {
    private static final String TAG = "message-1-42";
    private static final String OPEN = "flectar-mail-notification:1;open;1;7;42";
    private static final String ARCHIVE = "flectar-mail-notification:1;archive;1;7;42";
    private static final String REMINDER = "reminder-1-8-0";
    private static final String EVENT = ";8;0;1764068400000";
    private static final String OPEN_EVENT = "flectar-mail-notification:1;open;1;;" + EVENT;
    private static final String JOIN = "flectar-mail-notification:1;join;1;;" + EVENT;
    private static final String SNOOZE = "flectar-mail-notification:1;snooze;1;;" + EVENT;
    private static final String DISMISS = "flectar-mail-notification:1;dismiss;1;;" + EVENT;
    // Mail that came a minute ago and an event that starts in ten. Newer
    // Android drops a notification whose time is weeks in the past.
    private static final long RECEIVED = System.currentTimeMillis() - 60_000L;
    private static final long STARTS = System.currentTimeMillis() + 600_000L;

    private final Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();
    private final NotificationManager manager = context.getSystemService(NotificationManager.class);

    @Before
    public void nameChannels() {
        // From API 33 the user grants notifications at runtime, as the app
        // asks them to. The tests grant it as that user would.
        if (Build.VERSION.SDK_INT >= 33) {
            InstrumentationRegistry.getInstrumentation().getUiAutomation()
                    .grantRuntimePermission(context.getPackageName(),
                            Manifest.permission.POST_NOTIFICATIONS);
        }
        Notifications.nameChannels(context, "New mail", "New mail without sound",
                "Event reminders", "Event reminders without sound");
    }

    @After
    public void withdraw() {
        manager.cancelAll();
    }

    private StatusBarNotification shown(String tag) throws InterruptedException {
        // The system lists a notification a moment after it is posted.
        long until = SystemClock.uptimeMillis() + 5_000;
        while (SystemClock.uptimeMillis() < until) {
            for (StatusBarNotification shown : manager.getActiveNotifications()) {
                if (tag.equals(shown.getTag())) {
                    return shown;
                }
            }
            Thread.sleep(50);
        }
        return null;
    }

    private boolean show(boolean sound, String[] labels, String[] requests) {
        return Notifications.show(
                context,
                TAG,
                false,
                sound,
                "Ana",
                "Lunch?",
                "Lunch?\nShall we meet at noon?",
                "me@example.com",
                RECEIVED,
                0,
                1,
                OPEN,
                labels,
                requests,
                new boolean[labels.length],
                "New message");
    }

    private boolean remind(boolean sound, long endsAt) {
        return Notifications.show(
                context,
                REMINDER,
                true,
                sound,
                "Standup",
                "Today 10:00 \u2013 10:30",
                "Today 10:00 \u2013 10:30\nRoom 4",
                "me@example.com",
                STARTS,
                endsAt,
                1,
                OPEN_EVENT,
                new String[] {"Join", "Snooze", "Dismiss"},
                new String[] {JOIN, SNOOZE, DISMISS},
                new boolean[] {true, false, false},
                "");
    }

    private static Uri uri(String request) {
        return new Uri.Builder()
                .scheme(Notifications.SCHEME)
                .authority(Notifications.HOST)
                .appendPath(request)
                .build();
    }

    @Test
    public void theChannelsSeparateMailThatMayPlayTheSound() {
        NotificationChannel sounding = manager.getNotificationChannel(Notifications.NEW_MAIL);
        NotificationChannel quiet = manager.getNotificationChannel(Notifications.QUIET_MAIL);
        assertEquals("New mail", sounding.getName().toString());
        assertEquals(NotificationManager.IMPORTANCE_DEFAULT, sounding.getImportance());
        assertEquals("New mail without sound", quiet.getName().toString());
        assertEquals(NotificationManager.IMPORTANCE_LOW, quiet.getImportance());

        // Renaming keeps the channels.
        Notifications.nameChannels(context, "Correo nuevo", "Correo nuevo sin sonido",
                "Recordatorios de eventos", "Recordatorios de eventos sin sonido");
        assertEquals("Correo nuevo",
                manager.getNotificationChannel(Notifications.NEW_MAIL).getName().toString());
        assertEquals("Recordatorios de eventos sin sonido",
                manager.getNotificationChannel(Notifications.QUIET_REMINDERS).getName().toString());
    }

    @Test
    public void remindersPopUpWithOrWithoutTheSound() {
        NotificationChannel sounding = manager.getNotificationChannel(Notifications.EVENT_REMINDERS);
        NotificationChannel quiet = manager.getNotificationChannel(Notifications.QUIET_REMINDERS);
        assertEquals("Event reminders", sounding.getName().toString());
        assertEquals(NotificationManager.IMPORTANCE_HIGH, sounding.getImportance());
        assertNotNull(sounding.getSound());
        assertEquals("Event reminders without sound", quiet.getName().toString());
        assertEquals(NotificationManager.IMPORTANCE_HIGH, quiet.getImportance());
        assertNull(quiet.getSound());
        assertFalse(quiet.shouldVibrate());
    }

    @Test
    public void aReminderShowsAsAnEventUntilItEnds() throws Exception {
        long endsAt = System.currentTimeMillis() + 3_600_000L;
        assertTrue(remind(true, endsAt));
        StatusBarNotification shown = shown(REMINDER);
        assertNotNull(shown);
        Notification notification = shown.getNotification();
        assertEquals(Notifications.EVENT_REMINDERS, notification.getChannelId());
        // Do Not Disturb lets it through where the user allows events.
        assertEquals(Notification.CATEGORY_EVENT, notification.category);
        assertEquals("Standup",
                notification.extras.getCharSequence(Notification.EXTRA_TITLE).toString());
        assertEquals("Today 10:00 \u2013 10:30\nRoom 4",
                notification.extras.getCharSequence(Notification.EXTRA_BIG_TEXT).toString());
        // A secure lock screen hides it altogether.
        assertEquals(Notification.VISIBILITY_PRIVATE, notification.visibility);
        assertNull(notification.publicVersion);
        // It goes by itself as the event ends.
        long timeout = notification.getTimeoutAfter();
        assertTrue(String.valueOf(timeout), timeout > 3_500_000L && timeout <= 3_600_000L);
        assertEquals(3, notification.actions.length);
        assertEquals("Join", notification.actions[0].title.toString());
    }

    @Test
    public void quietRemindersGoToTheQuietChannel() throws Exception {
        assertTrue(remind(false, System.currentTimeMillis() + 3_600_000L));
        assertEquals(Notifications.QUIET_REMINDERS, shown(REMINDER).getNotification().getChannelId());
    }

    /**
     * Join opens the meeting from an activity, as Android 12 and later ask;
     * snooze and dismiss go to the receiver, without opening anything.
     */
    @Test
    public void joinStartsAnActivityAndTheOtherButtonsTheReceiver() throws Exception {
        assertTrue(remind(true, System.currentTimeMillis() + 3_600_000L));
        Notification notification = shown(REMINDER).getNotification();
        int existing = PendingIntent.FLAG_NO_CREATE | PendingIntent.FLAG_IMMUTABLE;
        PendingIntent join = PendingIntent.getActivity(context, 0,
                new Intent(context, JoinActivity.class).setData(uri(JOIN)), existing);
        assertNotNull(join);
        assertEquals(join, notification.actions[0].actionIntent);
        PendingIntent snooze = PendingIntent.getBroadcast(context, 0,
                new Intent(context, NotificationActionReceiver.class).setData(uri(SNOOZE)), existing);
        assertNotNull(snooze);
        assertEquals(snooze, notification.actions[1].actionIntent);
        assertNull(PendingIntent.getActivity(context, 0,
                new Intent(context, JoinActivity.class).setData(uri(SNOOZE)), existing));
    }

    @Test
    public void aMessageShowsWithItsButtonsAndGoesWhenWithdrawn() throws Exception {
        assertTrue(show(true, new String[] {"Mark as read", "Archive"},
                new String[] {"flectar-mail-notification:1;read;1;7;42", ARCHIVE}));
        StatusBarNotification shown = shown(TAG);
        assertNotNull(shown);
        Notification notification = shown.getNotification();
        assertEquals(Notifications.NEW_MAIL, notification.getChannelId());
        assertEquals("Ana", notification.extras.getCharSequence(Notification.EXTRA_TITLE).toString());
        assertEquals("Lunch?", notification.extras.getCharSequence(Notification.EXTRA_TEXT).toString());
        assertEquals("me@example.com",
                notification.extras.getCharSequence(Notification.EXTRA_SUB_TEXT).toString());
        // Android bundles the app's notifications itself.
        assertNull(notification.getGroup());
        assertEquals(Notification.CATEGORY_EMAIL, notification.category);
        assertEquals(1, notification.number);
        assertEquals(Notification.VISIBILITY_PRIVATE, notification.visibility);
        assertEquals("New message", notification.publicVersion.extras
                .getCharSequence(Notification.EXTRA_TITLE).toString());
        assertEquals(2, notification.actions.length);
        assertEquals("Archive", notification.actions[1].title.toString());

        Notifications.withdraw(context, new String[] {TAG, "summary-9"});
        long until = SystemClock.uptimeMillis() + 5_000;
        while (SystemClock.uptimeMillis() < until && shownNow(TAG)) {
            Thread.sleep(50);
        }
        assertFalse(shownNow(TAG));
    }

    private boolean shownNow(String tag) {
        for (StatusBarNotification shown : manager.getActiveNotifications()) {
            if (tag.equals(shown.getTag())) {
                return true;
            }
        }
        return false;
    }

    @Test
    public void aSummaryCountsEveryMessageItSumsUp() throws Exception {
        assertTrue(Notifications.show(
                context,
                "summary-1",
                false,
                false,
                "5 new messages",
                "Ana, Bo",
                "",
                "",
                RECEIVED,
                0,
                5,
                "flectar-mail-notification:1;open;1;;",
                new String[0],
                new String[0],
                new boolean[0],
                "5 new messages"));
        StatusBarNotification shown = shown("summary-1");
        assertNotNull(shown);
        Notification notification = shown.getNotification();
        assertEquals(5, notification.number);
        // The lock screen still tells how many came.
        assertEquals("5 new messages", notification.publicVersion.extras
                .getCharSequence(Notification.EXTRA_TITLE).toString());
        assertNull(notification.extras.getCharSequence(Notification.EXTRA_SUB_TEXT));
        assertEquals(0, notification.actions == null ? 0 : notification.actions.length);
    }

    @Test
    public void quietMailGoesToTheQuietChannel() throws Exception {
        assertTrue(show(false, new String[0], new String[0]));
        assertEquals(Notifications.QUIET_MAIL, shown(TAG).getNotification().getChannelId());
    }

    @Test
    public void tapsAndButtonsCarryTheirRequest() {
        Intent tap = new Intent(context, FlectarActivity.class)
                .setData(new android.net.Uri.Builder()
                        .scheme(Notifications.SCHEME)
                        .authority(Notifications.HOST)
                        .appendPath(OPEN)
                        .build());
        assertEquals(OPEN, Notifications.request(tap));
        assertNull(Notifications.request(new Intent(Intent.ACTION_VIEW)));
        assertNull(Notifications.request(null));
        Intent redirect = new Intent(Intent.ACTION_VIEW,
                android.net.Uri.parse("msauth://com.flectar.mail/abc?code=1"));
        assertNull(Notifications.request(redirect));
    }

    @Test
    public void notificationsShowOnThisEmulator() {
        // Granted above, or without asking before API 33.
        assertEquals(0, Notifications.availability(context));
        assertEquals(0, Notifications.backgroundChecks(context));
    }
}
