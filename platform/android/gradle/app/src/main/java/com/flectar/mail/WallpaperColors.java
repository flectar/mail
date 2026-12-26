package com.flectar.mail;

import android.annotation.TargetApi;
import android.content.Context;
import android.content.res.ColorStateList;
import android.os.Build;

/**
 * The color roles Android makes from the wallpaper, which the Material look
 * draws with (src/look/material.rs). They are the ones Jetpack Compose's
 * dynamicLightColorScheme and dynamicDarkColorScheme pick: Android 14 has a
 * color for each role, and Android 12 has the palettes the roles are tones
 * of. The error roles don't come from the wallpaper. Compose leaves them as
 * they are, but Android 14 has them stronger where the user asked for more
 * contrast, so the look takes them from there, as Google's
 * material-components-android does.
 */
final class WallpaperColors {
    private WallpaperColors() { }

    /**
     * Called from Rust before the window opens: the light scheme's roles and
     * then the dark one's, each in the order of MaterialScheme in
     * ui/looks/material/m3.slint. Empty before Android 12, which has none.
     */
    static int[] roles(Context context) {
        if (Build.VERSION.SDK_INT >= 34) {
            return named(context);
        }
        return Build.VERSION.SDK_INT >= 31 ? tones(context) : new int[0];
    }

    @TargetApi(34)
    private static int[] named(Context context) {
        int[] colors = new int[ROLES.length];
        for (int role = 0; role < colors.length; role++) {
            colors[role] = context.getColor(ROLES[role]);
        }
        return colors;
    }

    @TargetApi(34)
    private static final int[] ROLES = {
            android.R.color.system_primary_light,
            android.R.color.system_on_primary_light,
            android.R.color.system_primary_container_light,
            android.R.color.system_on_primary_container_light,
            android.R.color.system_secondary_light,
            android.R.color.system_on_secondary_light,
            android.R.color.system_secondary_container_light,
            android.R.color.system_on_secondary_container_light,
            android.R.color.system_tertiary_light,
            android.R.color.system_on_tertiary_light,
            android.R.color.system_tertiary_container_light,
            android.R.color.system_on_tertiary_container_light,
            android.R.color.system_error_light,
            android.R.color.system_on_error_light,
            android.R.color.system_error_container_light,
            android.R.color.system_on_error_container_light,
            android.R.color.system_surface_light,
            android.R.color.system_surface_dim_light,
            android.R.color.system_surface_bright_light,
            android.R.color.system_surface_container_lowest_light,
            android.R.color.system_surface_container_low_light,
            android.R.color.system_surface_container_light,
            android.R.color.system_surface_container_high_light,
            android.R.color.system_surface_container_highest_light,
            android.R.color.system_surface_variant_light,
            android.R.color.system_on_surface_light,
            android.R.color.system_on_surface_variant_light,
            android.R.color.system_outline_light,
            android.R.color.system_outline_variant_light,
            android.R.color.system_surface_dark,
            android.R.color.system_on_surface_dark,
            android.R.color.system_primary_dark,

            android.R.color.system_primary_dark,
            android.R.color.system_on_primary_dark,
            android.R.color.system_primary_container_dark,
            android.R.color.system_on_primary_container_dark,
            android.R.color.system_secondary_dark,
            android.R.color.system_on_secondary_dark,
            android.R.color.system_secondary_container_dark,
            android.R.color.system_on_secondary_container_dark,
            android.R.color.system_tertiary_dark,
            android.R.color.system_on_tertiary_dark,
            android.R.color.system_tertiary_container_dark,
            android.R.color.system_on_tertiary_container_dark,
            android.R.color.system_error_dark,
            android.R.color.system_on_error_dark,
            android.R.color.system_error_container_dark,
            android.R.color.system_on_error_container_dark,
            android.R.color.system_surface_dark,
            android.R.color.system_surface_dim_dark,
            android.R.color.system_surface_bright_dark,
            android.R.color.system_surface_container_lowest_dark,
            android.R.color.system_surface_container_low_dark,
            android.R.color.system_surface_container_dark,
            android.R.color.system_surface_container_high_dark,
            android.R.color.system_surface_container_highest_dark,
            android.R.color.system_surface_variant_dark,
            android.R.color.system_on_surface_dark,
            android.R.color.system_on_surface_variant_dark,
            android.R.color.system_outline_dark,
            android.R.color.system_outline_variant_dark,
            android.R.color.system_surface_light,
            android.R.color.system_on_surface_light,
            android.R.color.system_primary_light,
    };

    /** Also for the tests, on any Android from 12 on. */
    @TargetApi(31)
    static int[] tones(Context context) {
        // A surface is a tone between the ones Android has a color for: the
        // hue and chroma of its neutral color at another lightness. The error
        // roles are Material's own.
        ColorStateList neutral = ColorStateList.valueOf(
                context.getColor(android.R.color.system_neutral2_600));
        return new int[] {
                context.getColor(android.R.color.system_accent1_600),
                context.getColor(android.R.color.system_accent1_0),
                context.getColor(android.R.color.system_accent1_100),
                context.getColor(android.R.color.system_accent1_900),
                context.getColor(android.R.color.system_accent2_600),
                context.getColor(android.R.color.system_accent2_0),
                context.getColor(android.R.color.system_accent2_100),
                context.getColor(android.R.color.system_accent2_900),
                context.getColor(android.R.color.system_accent3_600),
                context.getColor(android.R.color.system_accent3_0),
                context.getColor(android.R.color.system_accent3_100),
                context.getColor(android.R.color.system_accent3_900),
                0xffb3261e,
                0xffffffff,
                0xfff9dedc,
                0xff410e0b,
                neutral.withLStar(98).getDefaultColor(),
                neutral.withLStar(87).getDefaultColor(),
                neutral.withLStar(98).getDefaultColor(),
                context.getColor(android.R.color.system_neutral2_0),
                neutral.withLStar(96).getDefaultColor(),
                neutral.withLStar(94).getDefaultColor(),
                neutral.withLStar(92).getDefaultColor(),
                context.getColor(android.R.color.system_neutral2_100),
                context.getColor(android.R.color.system_neutral2_100),
                context.getColor(android.R.color.system_neutral2_900),
                context.getColor(android.R.color.system_neutral2_700),
                context.getColor(android.R.color.system_neutral2_500),
                context.getColor(android.R.color.system_neutral2_200),
                context.getColor(android.R.color.system_neutral2_800),
                context.getColor(android.R.color.system_neutral2_50),
                context.getColor(android.R.color.system_accent1_200),

                context.getColor(android.R.color.system_accent1_200),
                context.getColor(android.R.color.system_accent1_800),
                context.getColor(android.R.color.system_accent1_700),
                context.getColor(android.R.color.system_accent1_100),
                context.getColor(android.R.color.system_accent2_200),
                context.getColor(android.R.color.system_accent2_800),
                context.getColor(android.R.color.system_accent2_700),
                context.getColor(android.R.color.system_accent2_100),
                context.getColor(android.R.color.system_accent3_200),
                context.getColor(android.R.color.system_accent3_800),
                context.getColor(android.R.color.system_accent3_700),
                context.getColor(android.R.color.system_accent3_100),
                0xfff2b8b5,
                0xff601410,
                0xff8c1d18,
                0xfff9dedc,
                neutral.withLStar(6).getDefaultColor(),
                neutral.withLStar(6).getDefaultColor(),
                neutral.withLStar(24).getDefaultColor(),
                neutral.withLStar(4).getDefaultColor(),
                context.getColor(android.R.color.system_neutral2_900),
                neutral.withLStar(12).getDefaultColor(),
                neutral.withLStar(17).getDefaultColor(),
                neutral.withLStar(22).getDefaultColor(),
                context.getColor(android.R.color.system_neutral2_700),
                context.getColor(android.R.color.system_neutral2_100),
                context.getColor(android.R.color.system_neutral2_200),
                context.getColor(android.R.color.system_neutral2_400),
                context.getColor(android.R.color.system_neutral2_700),
                context.getColor(android.R.color.system_neutral2_100),
                context.getColor(android.R.color.system_neutral2_800),
                context.getColor(android.R.color.system_accent1_600),
        };
    }
}
