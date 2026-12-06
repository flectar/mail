package com.flectar.mail;

import android.app.AlarmManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.os.Build;

/**
 * The alarm that starts the app for the next reminder before an event, as
 * calendars set theirs: exact, even while the device sleeps. Android grants
 * calendars that from version 13 on (USE_EXACT_ALARM), and versions 12 and
 * 12L until the user takes it back in Settings; without it the reminder may
 * come a few minutes late. {@link ReminderReceiver} hears the alarm.
 */
final class Reminders {
    private Reminders() {}

    /** Called from Rust: start the app at {@code at}, in milliseconds, or never for 0. */
    static void wake(Context context, long at) {
        AlarmManager alarms = context.getSystemService(AlarmManager.class);
        PendingIntent alarm = PendingIntent.getBroadcast(
                context,
                0,
                new Intent(context, ReminderReceiver.class),
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        if (at <= 0) {
            alarms.cancel(alarm);
            alarm.cancel();
            return;
        }
        if (Build.VERSION.SDK_INT < 31 || alarms.canScheduleExactAlarms()) {
            try {
                alarms.setExactAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, at, alarm);
                return;
            } catch (SecurityException error) {
                // Taken back since the check.
            }
        }
        alarms.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, at, alarm);
    }
}
