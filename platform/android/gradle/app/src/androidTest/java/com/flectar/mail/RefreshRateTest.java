package com.flectar.mail;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import android.view.WindowManager;

import androidx.test.ext.junit.runners.AndroidJUnit4;

import org.junit.Test;
import org.junit.runner.RunWith;

@RunWith(AndroidJUnit4.class)
public final class RefreshRateTest {
    private final WindowManager.LayoutParams attributes = new WindowManager.LayoutParams();

    @Test
    public void usesTheSuggestedRateWithoutSelectingADisplayMode() {
        assertTrue(FlectarActivity.preferHighRefreshRate(attributes, 60, 90));
        assertEquals(90f, attributes.preferredRefreshRate, 0f);
        assertEquals(0, attributes.preferredDisplayModeId);
    }

    @Test
    public void leavesTheWindowAloneWithoutADistinctHighRate() {
        assertFalse(FlectarActivity.preferHighRefreshRate(attributes, 60, 60));
        assertFalse(FlectarActivity.preferHighRefreshRate(attributes, 90, 60));
        assertFalse(FlectarActivity.preferHighRefreshRate(attributes, 0, 90));
        assertFalse(FlectarActivity.preferHighRefreshRate(attributes, Float.NaN, 90));
        assertFalse(FlectarActivity.preferHighRefreshRate(attributes, 60, Float.NaN));
        assertFalse(FlectarActivity.preferHighRefreshRate(attributes, 60, Float.POSITIVE_INFINITY));
        assertEquals(0f, attributes.preferredRefreshRate, 0f);
    }

    @Test
    public void keepsAnExistingWindowPreference() {
        attributes.preferredDisplayModeId = 1;
        assertFalse(FlectarActivity.preferHighRefreshRate(attributes, 60, 90));
        assertEquals(1, attributes.preferredDisplayModeId);
        assertEquals(0f, attributes.preferredRefreshRate, 0f);

        attributes.preferredDisplayModeId = 0;
        attributes.preferredRefreshRate = 120;
        assertFalse(FlectarActivity.preferHighRefreshRate(attributes, 60, 90));
        assertEquals(120f, attributes.preferredRefreshRate, 0f);
    }
}
