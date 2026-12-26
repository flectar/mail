package com.flectar.mail;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import android.content.Context;
import android.net.Uri;
import android.os.SystemClock;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import java.io.File;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;

/** Copies of another app's files, some of which it doesn't hand over as it should. */
@RunWith(AndroidJUnit4.class)
public final class SharedCopiesTest {
    private static final long SHORT_MS = 1_000;
    private static final long LONG_MS = 60_000;

    private final Context context = InstrumentationRegistry.getInstrumentation().getTargetContext();
    private final File directory = SharedCopies.directory(context);

    private static final class Result implements SharedCopies.Request {
        final CountDownLatch done = new CountDownLatch(1);
        volatile boolean active = true;
        List<String> paths;
        List<String> names;
        String error;

        @Override
        public boolean active() {
            return active;
        }

        @Override
        public void done(List<String> paths, List<String> names, String error) {
            assertEquals("handed over once", 1, done.getCount());
            this.paths = paths;
            this.names = names;
            this.error = error;
            done.countDown();
        }

        Result await() throws InterruptedException {
            assertTrue("copying ends", done.await(30, TimeUnit.SECONDS));
            return this;
        }
    }

    private Result copy(long patience, String... files) {
        List<Uri> uris = new ArrayList<>();
        for (String file : files) {
            uris.add(SharedFilesProvider.file(file));
        }
        Result result = new Result();
        SharedCopies.start(context, uris, patience, result);
        return result;
    }

    private int copies() {
        File[] files = directory.listFiles();
        return files == null ? 0 : files.length;
    }

    @After
    public void deleteCopies() {
        File[] files = directory.listFiles();
        if (files != null) {
            for (File file : files) {
                file.delete();
            }
        }
    }

    @Test
    public void onlyFilesThatCantBeReadOrDontFitAreLeftOut() throws Exception {
        int before = copies();
        Result result = copy(LONG_MS, "Plan.pdf", "fails.txt", "huge.mp4", "huge.mov", "Map.pdf")
                .await();
        assertEquals(Arrays.asList("Plan.pdf", "Map.pdf"), result.names);
        assertEquals("", result.error);
        assertEquals("nothing else stays", before + 2, copies());
        for (String path : result.paths) {
            assertArrayEquals(
                    SharedFilesProvider.CONTENT.getBytes(StandardCharsets.UTF_8),
                    Files.readAllBytes(new File(path).toPath()));
        }

        Result none = copy(LONG_MS, "huge.mp4").await();
        assertTrue(none.paths.isEmpty());
        assertEquals("There is not enough free space on this device.", none.error);
    }

    @Test
    public void aFileThatStopsComingEndsTheCopying() throws Exception {
        int before = copies();
        Result result = copy(SHORT_MS, "Plan.pdf", "stops.mp4", "Map.pdf").await();
        assertEquals(Arrays.asList("Plan.pdf"), result.names);
        assertEquals("", result.error);
        assertEquals(before + 1, copies());
    }

    @Test
    public void copyingEndsWithItsMessage() throws Exception {
        int before = copies();
        Result result = copy(LONG_MS, "stops.mp4");
        assertFalse(result.done.await(SHORT_MS, TimeUnit.MILLISECONDS));
        result.active = false;
        assertTrue(result.await().paths.isEmpty());
        assertEquals(before, copies());
    }

    @Test
    public void filesWithoutANameOrAnEndingGetOne() {
        String[][] expected = {
                {"Plan.pdf", "Plan.pdf"},
                {"photo", "photo.jpg"},
                {"unnamed.pdf", "unnamed.pdf"},
                {"primary:Pictures/unnamed photo", "unnamed photo.jpg"},
                {"unnamed", "unnamed"},
        };
        for (String[] pair : expected) {
            assertEquals(pair[1], SharedCopies.fileName(
                    context.getContentResolver(), SharedFilesProvider.file(pair[0])));
        }
    }

    @Test
    public void copiesOfAnEarlierProcessAreDeletedOnce() throws Exception {
        assertTrue(directory.isDirectory() || directory.mkdirs());
        File left = File.createTempFile("left", null, directory);
        SharedCopies.swept = false;
        SharedCopies.sweep(context);
        for (int i = 0; i < 100 && left.exists(); i++) {
            SystemClock.sleep(50);
        }
        assertFalse(left.exists());

        File current = File.createTempFile("current", null, directory);
        SharedCopies.sweep(context);
        SystemClock.sleep(500);
        assertTrue(current.exists());
    }
}
