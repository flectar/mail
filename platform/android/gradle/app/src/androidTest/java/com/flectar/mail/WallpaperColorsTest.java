package com.flectar.mail;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;
import static org.junit.Assume.assumeTrue;

import android.content.Context;
import android.graphics.Color;
import android.os.Build;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import org.junit.Test;
import org.junit.runner.RunWith;

/** The schemes Android makes from the wallpaper, as the Material look reads them. */
@RunWith(AndroidJUnit4.class)
public final class WallpaperColorsTest {
    /** MaterialScheme's roles in ui/looks/material/m3.slint. */
    private static final int ROLES = 32;
    private static final int SURFACE = 16;
    private static final int ON_SURFACE = 25;

    /**
     * The tone Material gives each role, light and then dark: its lightness
     * (L*), whatever color the wallpaper has.
     */
    private static final int[] TONES = {
            40, 100, 90, 10, 40, 100, 90, 10, 40, 100, 90, 10, 40, 100, 90, 12,
            98, 87, 98, 100, 96, 94, 92, 90, 90, 10, 30, 50, 80, 20, 95, 80,
            80, 20, 30, 90, 80, 20, 30, 90, 80, 20, 30, 90, 80, 20, 30, 90,
            6, 6, 24, 4, 10, 12, 17, 22, 30, 90, 80, 60, 30, 90, 20, 40,
    };

    private final Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();

    private static double lightness(int color) {
        double luminance = Color.luminance(color);
        return luminance > 216.0 / 24389.0
                ? 116.0 * Math.cbrt(luminance) - 16.0
                : luminance * 24389.0 / 27.0;
    }

    @Test
    public void everyRoleHasAColorSinceAndroid12() {
        int[] roles = WallpaperColors.roles(context);
        assertEquals(Build.VERSION.SDK_INT >= 31 ? 2 * ROLES : 0, roles.length);
        for (int role = 0; role < roles.length; role++) {
            assertEquals("role " + role + " is opaque", 0xff, Color.alpha(roles[role]));
        }
    }

    @Test
    public void theLightSchemeComesFirst() {
        assumeTrue(Build.VERSION.SDK_INT >= 31);
        int[] roles = WallpaperColors.roles(context);
        assertTrue(lightness(roles[SURFACE]) > 90);
        assertTrue(lightness(roles[ON_SURFACE]) < 20);
        assertTrue(lightness(roles[ROLES + SURFACE]) < 20);
        assertTrue(lightness(roles[ROLES + ON_SURFACE]) > 80);
    }

    @Test
    public void android12sPalettesGiveMaterialsTones() {
        assumeTrue(Build.VERSION.SDK_INT >= 31);
        int[] roles = WallpaperColors.tones(context);
        assertEquals(TONES.length, roles.length);
        for (int role = 0; role < roles.length; role++) {
            assertEquals("role " + role, TONES[role], lightness(roles[role]), 1.0);
        }
    }
}
