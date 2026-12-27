package com.flectar.mail;

import static org.junit.Assert.assertTrue;

import android.content.Context;
import android.content.pm.ActivityInfo;
import android.content.pm.ComponentInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.os.Build;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Set;
import java.util.TreeSet;

import org.junit.Test;
import org.junit.runner.RunWith;

/**
 * Android makes what the manifest names by its name, so R8 must leave all of
 * it in the package: the app's own classes and those of Google's libraries.
 */
@RunWith(AndroidJUnit4.class)
public final class ManifestClassesTest {
    /** Google's ML Kit finds its parts by names in a service's meta-data. */
    private static final String REGISTRAR = "com.google.firebase.components:";

    private final Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();

    private static void add(Set<String> names, ComponentInfo[] components) {
        if (components == null) {
            return;
        }
        for (ComponentInfo component : components) {
            String target = component instanceof ActivityInfo
                    ? ((ActivityInfo) component).targetActivity : null;
            // An alias is a name for the activity it opens, and no class.
            names.add(target == null ? component.name : target);
            if (component.metaData == null) {
                continue;
            }
            for (String key : component.metaData.keySet()) {
                if (key.startsWith(REGISTRAR)) {
                    names.add(key.substring(REGISTRAR.length()));
                }
            }
        }
    }

    @Test
    public void thePackageHoldsEveryClassAndroidStarts() throws Exception {
        PackageInfo installed = context.getPackageManager().getPackageInfo(context.getPackageName(),
                PackageManager.GET_ACTIVITIES | PackageManager.GET_SERVICES
                        | PackageManager.GET_RECEIVERS | PackageManager.GET_PROVIDERS
                        | PackageManager.GET_META_DATA
                        | PackageManager.MATCH_DISABLED_COMPONENTS);
        Set<String> names = new TreeSet<>();
        add(names, installed.activities);
        add(names, installed.services);
        add(names, installed.receivers);
        add(names, installed.providers);
        names.add(installed.applicationInfo.className);
        if (Build.VERSION.SDK_INT >= 28 && installed.applicationInfo.appComponentFactory != null) {
            names.add(installed.applicationInfo.appComponentFactory);
        }

        List<String> missing = new ArrayList<>();
        for (String name : names) {
            try {
                Class.forName(name, false, context.getClassLoader()).getDeclaredConstructor();
            } catch (ReflectiveOperationException | LinkageError error) {
                missing.add(name + ": " + error);
            }
        }
        assertTrue(missing.toString(), missing.isEmpty());
        // The manifest was read: the app's own are among them, and Google's.
        assertTrue(names.toString(), names.containsAll(Arrays.asList(
                FlectarApplication.class.getName(),
                FlectarActivity.class.getName(),
                JoinActivity.class.getName(),
                MailCheckJob.class.getName(),
                NotificationActionReceiver.class.getName(),
                ReminderReceiver.class.getName())));
        boolean google = false;
        for (String name : names) {
            google |= name.startsWith("com.google.");
        }
        assertTrue(names.toString(), google);
    }
}
