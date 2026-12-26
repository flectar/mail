package dev.slint.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;

import android.view.KeyEvent;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;

import androidx.test.ext.junit.runners.AndroidJUnit4;
import androidx.test.platform.app.InstrumentationRegistry;

import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.FutureTask;

import org.junit.Test;
import org.junit.runner.RunWith;

/** Drive the real Android editable and record the calls that cross into Slint. */
@RunWith(AndroidJUnit4.class)
public final class InputConnectionTest {
    private static final class RecordingView extends SlintInputView {
        final List<String> events = new ArrayList<>();

        RecordingView() {
            super(InstrumentationRegistry.getInstrumentation().getTargetContext());
            setTextInputClient(EditorInfo.TYPE_CLASS_TEXT);
            setTextInputEditingState(new EditState("", 0, 0, -1, -1));
        }

        @Override
        void sendTextToSlint(EditState state, boolean textChanged) {
            events.add((textChanged ? "edit " : "select ") + state.text + " selection "
                    + state.selectionStart + ".." + state.selectionEnd + " composing "
                    + state.composingStart + ".." + state.composingEnd);
        }

        @Override
        void sendKeyToSlint(KeyEvent event) {
            events.add(KeyEvent.keyCodeToString(event.getKeyCode()) + " " + event.getAction());
        }
    }

    private static void onMainThread(Runnable test) throws Exception {
        FutureTask<Void> task = new FutureTask<>(test, null);
        InstrumentationRegistry.getInstrumentation().runOnMainSync(task);
        task.get();
    }

    /** The connection that tells the keyboard about changes. Nothing else shows which one it is. */
    private static Object reporting(SlintInputView view) {
        try {
            Field connection = SlintInputView.class.getDeclaredField("mInputConnection");
            connection.setAccessible(true);
            return connection.get(view);
        } catch (ReflectiveOperationException e) {
            throw new AssertionError(e);
        }
    }

    @Test
    public void anEditReachesSlintBeforeTheKeyEvenInsideABatch() throws Exception {
        onMainThread(() -> {
            for (int key : new int[]{KeyEvent.KEYCODE_PERIOD, KeyEvent.KEYCODE_DEL, KeyEvent.KEYCODE_ENTER}) {
                RecordingView view = new RecordingView();
                InputConnection input = view.onCreateInputConnection(new EditorInfo());
                input.beginBatchEdit();
                input.setComposingText("hello", 1);
                input.finishComposingText();
                input.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, key));
                input.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, key));
                input.endBatchEdit();

                // A duplicate text snapshot at batch end would undo the key.
                String name = KeyEvent.keyCodeToString(key);
                assertEquals(Arrays.asList(
                        "edit hello selection 5..5 composing -1..-1",
                        name + " " + KeyEvent.ACTION_DOWN,
                        name + " " + KeyEvent.ACTION_UP), view.events);
            }
        });
    }

    @Test
    public void finishingCompositionAfterAKeyDoesNotReplayTheOldWord() throws Exception {
        onMainThread(() -> {
            RecordingView view = new RecordingView();
            InputConnection input = view.onCreateInputConnection(new EditorInfo());
            input.setComposingText("hello", 1);
            input.beginBatchEdit();
            input.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_PERIOD));
            input.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_PERIOD));
            input.finishComposingText();
            input.endBatchEdit();
            String name = KeyEvent.keyCodeToString(KeyEvent.KEYCODE_PERIOD);
            assertEquals(Arrays.asList(
                    "edit hello selection 5..5 composing 0..5",
                    name + " " + KeyEvent.ACTION_DOWN,
                    name + " " + KeyEvent.ACTION_UP), view.events);
        });
    }

    @Test
    public void keyboardCanCommitAndDeleteWithoutSendingKeyEvents() throws Exception {
        onMainThread(() -> {
            RecordingView view = new RecordingView();
            InputConnection input = view.onCreateInputConnection(new EditorInfo());
            assertTrue(input.beginBatchEdit());
            input.setComposingText("he", 1);
            assertTrue(input.beginBatchEdit());
            input.setComposingText("hello", 1);
            input.finishComposingText();
            assertTrue(input.endBatchEdit());
            assertTrue(view.events.isEmpty());
            input.commitText(".", 1);
            assertFalse(input.endBatchEdit());
            input.deleteSurroundingText(1, 0);

            assertEquals(Arrays.asList(
                    "edit hello. selection 6..6 composing -1..-1",
                    "edit hello selection 5..5 composing -1..-1"), view.events);
        });
    }

    // Slint may have selected something else by the time the word is marked.
    @Test
    public void markingAWordForCorrectionsIsNoChangeForSlint() throws Exception {
        onMainThread(() -> {
            RecordingView view = new RecordingView();
            InputConnection input = view.onCreateInputConnection(new EditorInfo());
            view.setTextInputEditingState(new SlintInputView.EditState("hello world", 2, 2, -1, -1));
            input.setComposingRegion(0, 5);
            input.finishComposingText();
            assertTrue(view.events.isEmpty());
            input.setSelection(0, 5);
            assertEquals(Arrays.asList(
                    "select hello world selection 0..5 composing -1..-1"), view.events);
        });
    }

    @Test
    public void onlyTheKeyboardMovesItsMarkWhileTheTextStays() throws Exception {
        onMainThread(() -> {
            RecordingView view = new RecordingView();
            InputConnection input = view.onCreateInputConnection(new EditorInfo());
            view.setTextInputEditingState(new SlintInputView.EditState("hello world", 11, 11, -1, -1));
            input.setComposingRegion(6, 11);
            view.setTextInputEditingState(new SlintInputView.EditState("hello world", 11, 10, -1, -1));
            input.setComposingText("moon", 1);
            input.finishComposingText();
            // The letter replaces the selection, not the word that was marked.
            view.setTextInputEditingState(new SlintInputView.EditState("hello moon", 10, 0, 6, 10));
            input.commitText("X", 1);
            assertEquals(Arrays.asList(
                    "edit hello moon selection 10..10 composing 6..10",
                    "edit X selection 1..1 composing -1..-1"), view.events);
        });
    }

    @Test
    public void anotherTextFromSlintEndsTheMark() throws Exception {
        onMainThread(() -> {
            RecordingView view = new RecordingView();
            InputConnection input = view.onCreateInputConnection(new EditorInfo());
            view.setTextInputEditingState(new SlintInputView.EditState("hello", 5, 5, -1, -1));
            input.setComposingRegion(0, 5);
            view.setTextInputEditingState(new SlintInputView.EditState("world", 5, 5, -1, -1));
            input.commitText("!", 1);
            assertEquals(Arrays.asList(
                    "edit world! selection 6..6 composing -1..-1"), view.events);
        });
    }

    // After it has bound a keyboard, Android asks for a connection that it drops.
    @Test
    public void aConnectionWorksBesideANewerOneUntilItIsClosed() throws Exception {
        onMainThread(() -> {
            RecordingView view = new RecordingView();
            InputConnection input = view.onCreateInputConnection(new EditorInfo());
            view.onCreateInputConnection(new EditorInfo());
            input.setComposingText("hello", 1);
            input.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_PERIOD));
            assertSame(input, reporting(view));
            InputConnection next = view.onCreateInputConnection(new EditorInfo());
            input.closeConnection();
            assertSame(next, reporting(view));
            input.commitText("lost", 1);
            next.commitText("!", 1);
            assertEquals(Arrays.asList(
                    "edit hello selection 5..5 composing 0..5",
                    KeyEvent.keyCodeToString(KeyEvent.KEYCODE_PERIOD) + " " + KeyEvent.ACTION_DOWN,
                    "edit hello! selection 6..6 composing -1..-1"), view.events);
        });
    }

    @Test
    public void aRestartedConnectionIgnoresKeysAndEditsFromTheOldOne() throws Exception {
        onMainThread(() -> {
            RecordingView view = new RecordingView();
            InputConnection old = view.onCreateInputConnection(new EditorInfo());
            InputConnection current = view.onCreateInputConnection(new EditorInfo());
            old.closeConnection();
            assertFalse(old.beginBatchEdit());
            assertFalse(old.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DEL)));
            old.commitText(".", 1);
            current.setComposingText("hi", 1);
            current.setComposingText("h", 1);
            current.setComposingText("", 1);
            assertEquals(Arrays.asList(
                    "edit hi selection 2..2 composing 0..2",
                    "edit h selection 1..1 composing 0..1",
                    "edit  selection 0..0 composing -1..-1"), view.events);
        });
    }

    @Test
    public void theSearchKeyArrivesAsReturn() throws Exception {
        onMainThread(() -> {
            RecordingView view = new RecordingView();
            EditorInfo info = new EditorInfo();
            view.onCreateInputConnection(info);
            assertEquals(EditorInfo.IME_ACTION_UNSPECIFIED, info.imeOptions & EditorInfo.IME_MASK_ACTION);

            view.setImeAction(EditorInfo.IME_ACTION_SEARCH);
            info = new EditorInfo();
            InputConnection input = view.onCreateInputConnection(info);
            assertEquals(EditorInfo.IME_ACTION_SEARCH, info.imeOptions & EditorInfo.IME_MASK_ACTION);
            assertTrue(input.performEditorAction(EditorInfo.IME_ACTION_SEARCH));
            String name = KeyEvent.keyCodeToString(KeyEvent.KEYCODE_ENTER);
            assertEquals(Arrays.asList(
                    name + " " + KeyEvent.ACTION_DOWN,
                    name + " " + KeyEvent.ACTION_UP), view.events);
        });
    }

    @Test
    public void readOnlySelectionHasNoKeyboardAndRejectsKeysFromThePreviousField() throws Exception {
        onMainThread(() -> {
            RecordingView view = new RecordingView();
            InputConnection old = view.onCreateInputConnection(new EditorInfo());
            view.setTextInputClient(EditorInfo.TYPE_NULL);
            view.setTextInputEditingState(new SlintInputView.EditState("mail", 0, 4, -1, -1));
            assertNull(view.onCreateInputConnection(new EditorInfo()));
            assertFalse(old.sendKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DEL)));
            old.commitText(".", 1);
            assertEquals(0, view.events.size());
        });
    }
}
