package com.flectar.mail;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

import android.content.Context;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import dalvik.system.BaseDexClassLoader;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileOutputStream;
import java.io.FileReader;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.Arrays;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;

/** The app's two looks, each a library of the package: which one a process loads. */
@RunWith(AndroidJUnit4.class)
public final class LookLibrariesTest {
    private final Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();
    private final File choice = new File(context.getCacheDir(), "look-test.json");
    private final File guard = new File(context.getCacheDir(), "look-test.guard");

    private boolean chooses(String saved) throws IOException {
        try (FileOutputStream output = new FileOutputStream(choice)) {
            output.write(saved.getBytes(StandardCharsets.UTF_8));
        }
        return FlectarApplication.materialLookSaved(choice);
    }

    @After
    public void removeChoice() {
        choice.delete();
        guard.delete();
    }

    @Test
    public void onlyASavedMaterialLookChoosesItsLibrary() throws IOException {
        choice.delete();
        assertFalse("nothing saved", FlectarApplication.materialLookSaved(choice));
        // As Settings saves it (src/system_look.rs).
        assertTrue(chooses("{\"look\":\"material\"}\n"));
        assertFalse(chooses("{\"look\":\"flectar\"}\n"));
        assertFalse("another system's look", chooses("{\"look\":\"windows\"}\n"));
        assertFalse(chooses("{}"));
        assertFalse(chooses("{"));
        assertFalse(chooses(""));
        char[] padding = new char[5000];
        Arrays.fill(padding, ' ');
        assertFalse("longer than Settings writes",
                chooses("{\"look\":\"material\"}" + new String(padding)));
    }

    @Test
    public void aStartThatLeftItsGuardTakesTheChoiceBack() throws IOException {
        guard.delete();
        assertTrue(chooses("{\"look\":\"material\"}\n"));
        assertFalse("the last start finished", FlectarApplication.wentBack(choice, guard));
        assertTrue(FlectarApplication.materialLookSaved(choice));

        assertTrue(guard.createNewFile());
        assertTrue("the last start didn't", FlectarApplication.wentBack(choice, guard));
        assertFalse(guard.exists());
        assertFalse(FlectarApplication.materialLookSaved(choice));
        // As the app reads it for Settings (src/system_look.rs).
        assertEquals("{\"look\":\"flectar\",\"stopped\":\"material\"}\n",
                new String(Files.readAllBytes(choice.toPath()), StandardCharsets.UTF_8));
        assertFalse("nothing is left to take back", FlectarApplication.wentBack(choice, guard));
    }

    @Test
    public void thePackageHoldsBothLooksAndWhatStartsThem() {
        BaseDexClassLoader loader = (BaseDexClassLoader) context.getClassLoader();
        assertNotNull(loader.findLibrary(FlectarApplication.OWN_LOOK));
        assertNotNull(loader.findLibrary(FlectarApplication.MATERIAL_LOOK));
        assertNotNull(loader.findLibrary("flectar_mail_entry"));
        assertTrue(FlectarApplication.materialLookPackaged());
    }

    @Test
    public void theProcessRunsTheSavedLookAlone() throws IOException {
        boolean material = FlectarApplication.materialLookSaved(
                FlectarApplication.choiceFile(context));
        assertFalse(FlectarApplication.materialLookFailed());
        // And not by a class that found none loaded (loadIfNone), which
        // knows nothing of the saved look.
        assertTrue("loaded as the process started", FlectarApplication.loadedAsItStarted());
        assertEquals(new File(FlectarApplication.choiceFile(context).getParentFile(), "look.guard"),
                FlectarApplication.guardFile(context));
        assertEquals(material, FlectarApplication.runsMaterialLook());
        // Two libraries of the app in one process would each keep the app's
        // state, and Java would call into whichever came first.
        boolean ownLoaded = false;
        boolean materialLoaded = false;
        try (BufferedReader maps = new BufferedReader(new FileReader("/proc/self/maps"))) {
            for (String line = maps.readLine(); line != null; line = maps.readLine()) {
                ownLoaded |= line.endsWith("/lib" + FlectarApplication.OWN_LOOK + ".so");
                materialLoaded |= line.endsWith("/lib" + FlectarApplication.MATERIAL_LOOK + ".so");
            }
        }
        assertEquals(!material, ownLoaded);
        assertEquals(material, materialLoaded);
    }
}
