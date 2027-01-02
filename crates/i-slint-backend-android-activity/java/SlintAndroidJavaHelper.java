// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell:ignore drawables javahelper Spannable tbstart tbend

package dev.slint.android;

import android.animation.ValueAnimator;
import android.app.Activity;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.res.Configuration;
import android.content.res.Resources;
import android.content.res.TypedArray;
import android.graphics.Insets;
import android.graphics.PorterDuff;
import android.graphics.Rect;
import android.graphics.drawable.Drawable;
import android.os.Build;
import android.provider.Settings;
import android.text.Editable;
import android.text.Selection;
import android.text.SpannableStringBuilder;
import android.text.TextUtils;
import android.util.Log;
import android.view.ActionMode;
import android.view.Choreographer;
import android.view.Gravity;
import android.view.HapticFeedbackConstants;
import android.view.Menu;
import android.view.MenuItem;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewConfiguration;
import android.view.WindowInsets;
import android.view.WindowInsetsAnimation;
import android.view.WindowInsetsController;
import android.view.WindowMetrics;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.CursorAnchorInfo;
import android.view.inputmethod.ExtractedText;
import android.view.inputmethod.ExtractedTextRequest;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.Magnifier;
import android.widget.PopupWindow;
import android.window.OnBackInvokedDispatcher;
import java.text.Bidi;
import java.util.List;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.FutureTask;

class InputHandle extends ImageView {
    // The ids that callback_move_cursor_handle in javahelper.rs expects.
    static final int CURSOR = 0;
    static final int SELECTION_START = 1;
    static final int SELECTION_END = 2;

    private final SlintInputView mRootView;
    private final PopupWindow mPopupWindow;
    private final int mId;
    private int mOffsetX;
    // Whether it is at a letter that is written from right to left, and whether it hangs as there.
    private boolean mAtRtl;
    private boolean mHangsAsAtRtl;
    private int mCursorX;
    private int mCursorY;
    private float mDownX;
    private float mDownY;
    private int mDownOffset;
    private float mPressedX;
    private float mPressedY;
    private float mFingerX;
    private boolean mHeld;
    private boolean mOutOfView;
    private boolean mHadMenu;

    public InputHandle(SlintInputView rootView, int id) {
        super(rootView.getContext());
        mRootView = rootView;
        mId = id;
        Context ctx = rootView.getContext();
        mPopupWindow = new PopupWindow(ctx, null, android.R.attr.textSelectHandleWindowStyle);
        mPopupWindow.setSplitTouchEnabled(true);
        mPopupWindow.setClippingEnabled(false);
        hang(false);
        mPopupWindow.setContentView(this);
    }

    // As Android's own, the handles of a selection hang outside it. Letters that are written
    // from right to left start on its right.
    private void hang(boolean atRtl) {
        int attr = android.R.attr.textSelectHandle;
        int offsetQuarters = 2;
        if (mId != CURSOR) {
            boolean left = (mId == SELECTION_START) != atRtl;
            attr = left ? android.R.attr.textSelectHandleLeft : android.R.attr.textSelectHandleRight;
            offsetQuarters = left ? 3 : 1;
        }
        TypedArray a = getContext().getTheme().obtainStyledAttributes(new int[] { attr });
        Drawable drawable = a.getDrawable(0);
        a.recycle();
        int width = drawable.getIntrinsicWidth();
        mOffsetX = offsetQuarters * width / 4;
        mPopupWindow.setWidth(width);
        mPopupWindow.setHeight(drawable.getIntrinsicHeight());
        setImageDrawable(drawable);
        mHangsAsAtRtl = atRtl;
    }

    @Override
    public boolean onTouchEvent(MotionEvent ev) {
        switch (ev.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                mDownX = ev.getRawX();
                mDownY = ev.getRawY();
                mDownOffset = mRootView.getCursorOffset();
                mPressedX = mDownX - mCursorX;
                mPressedY = mDownY - mCursorY;
                mFingerX = mDownX;
                mHeld = true;
                mHadMenu = mRootView.hasActionMenu();
                magnify();
                if (mId == CURSOR) {
                    mRootView.holdCursorHandle();
                }
                break;
            case MotionEvent.ACTION_MOVE:
                mFingerX = ev.getRawX();
                magnify();
                mRootView.finishActionMenu();
                SlintAndroidJavaHelper.moveCursorHandle(mId, Math.round(ev.getRawX() - mPressedX),
                        Math.round(ev.getRawY() - mPressedY));
                break;
            case MotionEvent.ACTION_UP:
                if (mId == CURSOR && isTap(ev)) {
                    if (mHadMenu) {
                        mRootView.finishActionMenu();
                    } else {
                        mRootView.showActionMenu();
                    }
                }
                release();
                break;
            case MotionEvent.ACTION_CANCEL:
                release();
                break;
        }
        return true;
    }

    // A drag to the next letter can be as short as a tap.
    private boolean isTap(MotionEvent ev) {
        int slop = ViewConfiguration.get(getContext()).getScaledTouchSlop();
        return mRootView.getCursorOffset() == mDownOffset
                && Math.hypot(ev.getRawX() - mDownX, ev.getRawY() - mDownY) <= slop;
    }

    // As in Android's own text fields, the middle of the line shows above the finger. Past the
    // end of the line it stays there.
    private void magnify() {
        float past = mFingerX - mPressedX - mCursorX;
        float letter = mRootView.getCursorHeight() / 2f;
        mRootView.magnify(mFingerX - past + Math.max(-letter, Math.min(letter, past)), mCursorY);
    }

    private void release() {
        boolean held = mHeld;
        mHeld = false;
        mRootView.hideMagnifier();
        if (mId == CURSOR) {
            mRootView.showCursorHandle();
        } else if (held) {
            mRootView.showActionMenu();
        }
        if (mOutOfView) {
            hide();
        } else if (mPopupWindow.isShowing()) {
            place();
        }
    }

    // The place in the text went out of view. As with Android's own handles, one that a
    // finger holds stays until it lifts, since the drag would end with its window.
    public void leaveView() {
        mOutOfView = true;
        if (mHeld) {
            mRootView.hideMagnifier();
        } else {
            hide();
        }
    }

    static boolean isHeld(InputHandle handle) {
        return handle != null && handle.mHeld;
    }

    public void setPosition(int x, int y, boolean atRtl) {
        mCursorX = x;
        mCursorY = y;
        mAtRtl = atRtl;
        mOutOfView = false;
        place();
        if (mHeld) {
            magnify();
        }
    }

    private void place() {
        // It doesn't turn under a finger.
        if (!mHeld && mAtRtl != mHangsAsAtRtl) {
            hang(mAtRtl);
        }
        int x = mCursorX - mOffsetX;
        int y = mCursorY;
        if (mPopupWindow.isShowing()) {
            mPopupWindow.update(x, y, -1, -1);
        } else {
            mPopupWindow.showAtLocation(mRootView, Gravity.NO_GRAVITY, x, y);
        }
    }

    public void hide() {
        if (mHeld) {
            mHeld = false;
            mRootView.hideMagnifier();
        }
        mPopupWindow.dismiss();
    }

    public void setHandleColor(int color) {
        // ImageView mutates the drawable before applying the filter, so other drawables
        // of the same resource keep their color.
        setColorFilter(color, PorterDuff.Mode.SRC_IN);
    }
}

class SlintInputView extends View {
    private int mInputType = EditorInfo.TYPE_CLASS_TEXT;
    private int mImeAction = EditorInfo.IME_ACTION_UNSPECIFIED;
    private boolean mKeepsFormatting = false;
    private SlintEditable mEditable;
    private SlintInputConnection mInputConnection;
    private EditState mLastKnownSlintState;
    private boolean mRestartInputPending = false;
    // Whether a Slint text input is connected to the input method.
    private boolean mHasClient = false;

    private InputHandle mCursorHandle;
    private InputHandle mLeftHandle;
    private InputHandle mRightHandle;
    private Integer mHandleColor;
    // As in Android's own text fields, the cursor's handle comes with a tap on the text, and goes
    // with the next change of the text or this long after a finger has last touched either.
    private static final int CURSOR_HANDLE_STAYS_MS = 4000;
    private boolean mCursorHandleWanted = false;
    private final Runnable mHideCursorHandle = this::hideCursorHandle;
    // Where the last update has put the only handle there is, the cursor's.
    private int mCursorHandleX;
    private int mCursorHandleY;
    private boolean mCursorHandlePlaced = false;
    private int mCursorHeight;
    private Magnifier mMagnifier;
    private boolean mMagnifies = false;
    // What it shows is drawn by Slint, of which Android's own views know nothing.
    private final Choreographer.FrameCallback mMagnifierFrame = time -> updateMagnifier();
    private final Rect mSelectionRect = new Rect();
    private ActionMode mCurrentActionMode;
    private boolean mActionMenuDeferred = false;

    // The ids that callback_popup_menu_action in javahelper.rs expects.
    private static final int MENU_CUT = 0;
    private static final int MENU_COPY = 1;
    private static final int MENU_PASTE = 2;
    private static final int MENU_SELECT_ALL = 3;
    private static final int MENU_PASTE_AS_PLAIN_TEXT = 4;

    static final class EditState {
        final String text;
        final int selectionStart;
        final int selectionEnd;
        final int composingStart;
        final int composingEnd;

        EditState(String text, int selectionStart, int selectionEnd, int composingStart, int composingEnd) {
            this.text = text;
            this.selectionStart = selectionStart;
            this.selectionEnd = selectionEnd;
            boolean hasComposing = composingStart >= 0 && composingStart < composingEnd;
            this.composingStart = hasComposing ? composingStart : -1;
            this.composingEnd = hasComposing ? composingEnd : -1;
        }

        boolean matchesSelection(SlintEditable e) {
            return e.getSelectionStart() == selectionStart && e.getSelectionEnd() == selectionEnd;
        }
    }

    private class SlintEditable extends SpannableStringBuilder {
        private int mBatchEditNestDepth = 0;
        private String mTextWhenBeginBatchEdit;
        private int mSelectionStartWhenBeginBatchEdit;
        private int mSelectionEndWhenBeginBatchEdit;
        private int mComposingStartWhenBeginBatchEdit;
        private int mComposingEndWhenBeginBatchEdit;
        // Only used for setComposingRegion, which sets the span BaseInputConnection looks for.
        private final BaseInputConnection mDummyConnection;

        SlintEditable() {
            super();
            Editable self = this;
            mDummyConnection = new BaseInputConnection(SlintInputView.this, true) {
                @Override
                public Editable getEditable() {
                    return self;
                }
            };
        }

        void beginBatchEdit() {
            mBatchEditNestDepth++;
            if (mBatchEditNestDepth == 1) {
                mTextWhenBeginBatchEdit = toString();
                mSelectionStartWhenBeginBatchEdit = getSelectionStart();
                mSelectionEndWhenBeginBatchEdit = getSelectionEnd();
                mComposingStartWhenBeginBatchEdit = getComposingStart();
                mComposingEndWhenBeginBatchEdit = getComposingEnd();
            }
        }

        void endBatchEdit() {
            if (mBatchEditNestDepth == 0) {
                Log.e("slint", "endBatchEdit called without a matching beginBatchEdit");
                return;
            }
            if (mBatchEditNestDepth == 1) {
                boolean textChanged = !toString().equals(mTextWhenBeginBatchEdit);
                boolean selectionChanged = mSelectionStartWhenBeginBatchEdit != getSelectionStart()
                        || mSelectionEndWhenBeginBatchEdit != getSelectionEnd();
                boolean composingChanged = mComposingStartWhenBeginBatchEdit != getComposingStart()
                        || mComposingEndWhenBeginBatchEdit != getComposingEnd();
                notifyIfNeeded(textChanged, selectionChanged, composingChanged);
            }
            mBatchEditNestDepth--;
        }

        void setComposingRange(int start, int end) {
            if (start < 0 || start >= end) {
                BaseInputConnection.removeComposingSpans(this);
            } else {
                mDummyConnection.setComposingRegion(start, end);
            }
        }

        void setEditingState(EditState state) {
            beginBatchEdit();
            // As in Android's own text fields, a new selection leaves the composing region to the
            // input method. Slint doesn't know it.
            if (!toString().equals(state.text)) {
                replace(0, length(), state.text);
                setComposingRange(state.composingStart, state.composingEnd);
            }
            Selection.setSelection(this, state.selectionStart, state.selectionEnd);
            endBatchEdit();
        }

        @Override
        public SpannableStringBuilder replace(int start, int end, CharSequence tb, int tbstart, int tbend) {
            boolean textChanged = end - start != tbend - tbstart;
            for (int i = 0; i < end - start && !textChanged; i++) {
                textChanged |= charAt(start + i) != tb.charAt(tbstart + i);
            }
            int selectionStart = getSelectionStart();
            int selectionEnd = getSelectionEnd();
            int composingStart = getComposingStart();
            int composingEnd = getComposingEnd();

            super.replace(start, end, tb, tbstart, tbend);
            if (textChanged) {
                hideCursor();
            }

            if (mBatchEditNestDepth > 0) {
                return this;
            }
            boolean selectionChanged = getSelectionStart() != selectionStart || getSelectionEnd() != selectionEnd;
            boolean composingChanged = getComposingStart() != composingStart || getComposingEnd() != composingEnd;
            notifyIfNeeded(textChanged, selectionChanged, composingChanged);
            return this;
        }

        private void notifyIfNeeded(boolean textChanged, boolean selectionChanged, boolean composingChanged) {
            if (textChanged || selectionChanged || composingChanged) {
                didChangeEditingState(this);
            }
        }

        int getSelectionStart() {
            return Selection.getSelectionStart(this);
        }

        int getSelectionEnd() {
            return Selection.getSelectionEnd(this);
        }

        int getComposingStart() {
            return BaseInputConnection.getComposingSpanStart(this);
        }

        int getComposingEnd() {
            return BaseInputConnection.getComposingSpanEnd(this);
        }
    }

    private class SlintInputConnection extends BaseInputConnection {
        private final SlintEditable mConnectionEditable;
        private final InputMethodManager mImm;
        private ExtractedTextRequest mExtractRequest;
        private boolean mMonitorCursorUpdate = false;
        private CursorAnchorInfo.Builder mCursorAnchorInfoBuilder;
        private final ExtractedText mExtractedText = new ExtractedText();
        private int mBatchEditNestDepth = 0;
        private boolean mClosed = false;

        SlintInputConnection() {
            super(SlintInputView.this, true);
            mConnectionEditable = mEditable;
            mImm = getContext().getSystemService(InputMethodManager.class);
        }

        // A restart can replace the connection even when the field and its text stay the same, and
        // Android closes the old one then. After it has bound a keyboard, it also asks for one that
        // it drops, so the newest isn't always in use.
        private boolean isCurrent() {
            if (!mHasClient || mClosed || mConnectionEditable != mEditable) {
                return false;
            }
            // The keyboard calls the one in use, which has to report to it.
            mInputConnection = this;
            return true;
        }

        private ExtractedText getExtractedText(ExtractedTextRequest request) {
            mExtractedText.startOffset = 0;
            mExtractedText.partialStartOffset = -1;
            mExtractedText.partialEndOffset = -1;
            mExtractedText.selectionStart = mConnectionEditable.getSelectionStart();
            mExtractedText.selectionEnd = mConnectionEditable.getSelectionEnd();
            mExtractedText.text = request == null || (request.flags & GET_TEXT_WITH_STYLES) == 0
                    ? mConnectionEditable.toString()
                    : mConnectionEditable;
            return mExtractedText;
        }

        private CursorAnchorInfo getCursorAnchorInfo() {
            if (mCursorAnchorInfoBuilder == null) {
                mCursorAnchorInfoBuilder = new CursorAnchorInfo.Builder();
            } else {
                mCursorAnchorInfoBuilder.reset();
            }
            mCursorAnchorInfoBuilder.setSelectionRange(mConnectionEditable.getSelectionStart(),
                    mConnectionEditable.getSelectionEnd());
            int composingStart = mConnectionEditable.getComposingStart();
            int composingEnd = mConnectionEditable.getComposingEnd();
            if (composingStart >= 0 && composingEnd > composingStart) {
                mCursorAnchorInfoBuilder.setComposingText(composingStart,
                        mConnectionEditable.toString().subSequence(composingStart, composingEnd));
            } else {
                mCursorAnchorInfoBuilder.setComposingText(-1, "");
            }
            return mCursorAnchorInfoBuilder.build();
        }

        @Override
        public Editable getEditable() {
            return isCurrent() ? mConnectionEditable : null;
        }

        @Override
        public boolean beginBatchEdit() {
            if (!isCurrent()) {
                return false;
            }
            mConnectionEditable.beginBatchEdit();
            mBatchEditNestDepth += 1;
            return true;
        }

        @Override
        public boolean endBatchEdit() {
            if (mBatchEditNestDepth == 0) {
                return false;
            }
            mBatchEditNestDepth -= 1;
            mConnectionEditable.endBatchEdit();
            return mBatchEditNestDepth > 0;
        }

        @Override
        public boolean sendKeyEvent(android.view.KeyEvent event) {
            // System keys such as Back don't edit text, so they needn't stay ordered with the text
            // updates. Android's dispatch lets them reach the activity when Slint ignores them.
            if (event.isSystem()) {
                return super.sendKeyEvent(event);
            }
            if (!isCurrent()) {
                return false;
            }
            SlintInputView.this.didChangeEditingState(mConnectionEditable);
            sendKeyToSlint(event);
            return true;
        }

        @Override
        public boolean deleteSurroundingText(int beforeLength, int afterLength) {
            if (mConnectionEditable.getSelectionStart() == -1) {
                return true;
            }
            return super.deleteSurroundingText(beforeLength, afterLength);
        }

        @Override
        public boolean setComposingText(CharSequence text, int newCursorPosition) {
            if (!beginBatchEdit()) {
                return false;
            }
            try {
                return text.length() == 0
                        ? super.commitText(text, newCursorPosition)
                        : super.setComposingText(text, newCursorPosition);
            } finally {
                endBatchEdit();
            }
        }

        // Returning null, as BaseInputConnection does, tells the input method that the editor can't
        // provide its text, and some then turn off suggestions and gesture typing.
        @Override
        public ExtractedText getExtractedText(ExtractedTextRequest request, int flags) {
            if (!isCurrent()) {
                return null;
            }
            boolean textMonitor = (flags & GET_EXTRACTED_TEXT_MONITOR) != 0;
            mExtractRequest = textMonitor ? request : null;
            return getExtractedText(request);
        }

        @Override
        public boolean requestCursorUpdates(int cursorUpdateMode) {
            if (!isCurrent()) {
                return false;
            }
            if ((cursorUpdateMode & CURSOR_UPDATE_IMMEDIATE) != 0) {
                mImm.updateCursorAnchorInfo(SlintInputView.this, getCursorAnchorInfo());
            }
            mMonitorCursorUpdate = (cursorUpdateMode & CURSOR_UPDATE_MONITOR) != 0;
            return true;
        }

        @Override
        public void closeConnection() {
            SlintInputConnection latest = mInputConnection;
            // Ends the composition, like a call of the keyboard.
            super.closeConnection();
            for (; mBatchEditNestDepth > 0; mBatchEditNestDepth--) {
                mConnectionEditable.endBatchEdit();
            }
            mClosed = true;
            mInputConnection = latest == this ? null : latest;
        }

        @Override
        public boolean setSelection(int start, int end) {
            if (!beginBatchEdit()) {
                return false;
            }
            try {
                return super.setSelection(start, end);
            } finally {
                endBatchEdit();
            }
        }

        // Through TextInput, like the floating menu, so that it applies its rules, such as not
        // copying passwords.
        @Override
        public boolean performContextMenuAction(int id) {
            if (!isCurrent()) {
                return false;
            }
            int action;
            if (id == android.R.id.cut) {
                action = MENU_CUT;
            } else if (id == android.R.id.copy) {
                action = MENU_COPY;
            } else if (id == android.R.id.paste) {
                action = MENU_PASTE;
            } else if (id == android.R.id.selectAll) {
                action = MENU_SELECT_ALL;
            } else if (id == android.R.id.pasteAsPlainText) {
                action = MENU_PASTE_AS_PLAIN_TEXT;
            } else {
                return false;
            }
            SlintAndroidJavaHelper.popupMenuAction(action);
            return true;
        }

        // InputMethodManager.updateSelection skips the update if nothing changed since the last call.
        void didChangeEditingState() {
            // A key can flush edits to Slint mid-batch. The keyboard must only see the final state.
            if (mBatchEditNestDepth > 0) {
                return;
            }
            mImm.updateSelection(SlintInputView.this, mConnectionEditable.getSelectionStart(),
                    mConnectionEditable.getSelectionEnd(), mConnectionEditable.getComposingStart(),
                    mConnectionEditable.getComposingEnd());
            if (mExtractRequest != null) {
                mImm.updateExtractedText(SlintInputView.this, mExtractRequest.token, getExtractedText(mExtractRequest));
            }
            if (mMonitorCursorUpdate) {
                mImm.updateCursorAnchorInfo(SlintInputView.this, getCursorAnchorInfo());
            }
        }
    }

    public SlintInputView(Context context) {
        super(context);
        // Out of the focus order until a text input wants the keyboard: a focused text editor makes Android show
        // the keyboard by itself when a window of the app gets focus, and without touch mode (a D-pad, a hardware
        // keyboard, Android TV) the view gets the focus without a touch.
        setFocusable(false);
        mEditable = new SlintEditable();
    }

    @Override
    public boolean onCheckIsTextEditor() {
        return true;
    }

    void setKeyboardWanted(boolean wanted) {
        setFocusable(wanted);
        setFocusableInTouchMode(wanted);
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo outAttrs) {
        if (!mHasClient) {
            mInputConnection = null;
            return null;
        }
        outAttrs.inputType = mInputType;
        outAttrs.imeOptions = mImeAction | EditorInfo.IME_FLAG_NO_EXTRACT_UI;
        mInputConnection = new SlintInputConnection();
        outAttrs.initialSelStart = mEditable.getSelectionStart();
        outAttrs.initialSelEnd = mEditable.getSelectionEnd();
        return mInputConnection;
    }

    void sendKeyToSlint(android.view.KeyEvent event) {
        int unicodeChar = event.getUnicodeChar();
        if ((unicodeChar & android.view.KeyCharacterMap.COMBINING_ACCENT) != 0) {
            unicodeChar = 0;
        }
        SlintAndroidJavaHelper.inputMethodKeyEvent(event.getKeyCode(), unicodeChar, event.getAction(),
                event.getRepeatCount());
    }

    void sendTextToSlint(EditState state, boolean textChanged) {
        SlintAndroidJavaHelper.updateText(state.text, state.selectionEnd, state.selectionStart, textChanged);
    }

    private void didChangeEditingState(SlintEditable editable) {
        if (editable != mEditable || !mHasClient) {
            return;
        }
        if (mLastKnownSlintState != null) {
            String text = editable.toString();
            boolean textChanged = !mLastKnownSlintState.text.equals(text);
            // Input methods mark the word that a tap puts the cursor in as composing. That changes
            // nothing for Slint, which may have selected something else by then.
            if (textChanged || !mLastKnownSlintState.matchesSelection(editable)) {
                mLastKnownSlintState = new EditState(text, editable.getSelectionStart(),
                        editable.getSelectionEnd(), editable.getComposingStart(), editable.getComposingEnd());
                sendTextToSlint(mLastKnownSlintState, textChanged);
            }
        }
        if (mInputConnection != null && mInputConnection.mConnectionEditable == editable) {
            mInputConnection.didChangeEditingState();
        }
    }

    public void clearTextInputClient() {
        mHasClient = false;
        mLastKnownSlintState = null;
        // Some keyboards cache the old state, so restart unless the keyboard is still showing.
        WindowInsets insets = getRootWindowInsets();
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R || insets == null
                || !insets.isVisible(WindowInsets.Type.ime())) {
            getContext().getSystemService(InputMethodManager.class).restartInput(this);
        }
    }

    public void setTextInputClient(int inputType) {
        mInputType = inputType;
        // A read-only selection supplies the text menu, but never opens an input connection.
        mHasClient = inputType != EditorInfo.TYPE_NULL;
        mEditable = new SlintEditable();
        mLastKnownSlintState = null;
        mRestartInputPending = mHasClient;
    }

    // What the keyboard's Return key says. BaseInputConnection turns the action into that key.
    void setImeAction(int imeAction) {
        mImeAction = imeAction;
    }

    void setKeepsFormatting(boolean keepsFormatting) {
        mKeepsFormatting = keepsFormatting;
    }

    public void setTextInputEditingState(EditState state) {
        if (mEditable.getComposingStart() >= 0 && !mEditable.toString().equals(state.text)) {
            // Input methods don't expect the editor to change the composition, and only reset their
            // state on a restart.
            mRestartInputPending = true;
        }
        if (hasHeldHandle() && !state.matchesSelection(mEditable) && ticksAtHandles()) {
            performHapticFeedback(HapticFeedbackConstants.TEXT_HANDLE_MOVE);
        }
        mLastKnownSlintState = state;
        mEditable.setEditingState(state);
        if (mRestartInputPending) {
            getContext().getSystemService(InputMethodManager.class).restartInput(this);
            mRestartInputPending = false;
        }
    }

    @Override
    protected void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        SlintAndroidJavaHelper.setNightMode(newConfig.uiMode & Configuration.UI_MODE_NIGHT_MASK);
        SlintAndroidJavaHelper.setFontScale(newConfig.fontScale);
    }

    private InputHandle updateHandle(InputHandle handle, int id, int x, int y, boolean atRtl) {
        if (x == -1) {
            if (handle != null) {
                handle.leaveView();
            }
            return handle;
        }
        if (handle == null) {
            handle = new InputHandle(this, id);
            if (mHandleColor != null) {
                handle.setHandleColor(mHandleColor);
            }
        }
        handle.setPosition(x, y, atRtl);
        return handle;
    }

    // Whether the letter at that place in the text is written from right to left.
    private boolean isRtlAt(int offset) {
        if (offset < 0 || offset >= mEditable.length()) {
            return false;
        }
        int start = TextUtils.lastIndexOf(mEditable, '\n', offset - 1) + 1;
        int end = TextUtils.indexOf(mEditable, '\n', offset) + 1;
        if (end == 0) {
            end = mEditable.length();
        }
        char[] paragraph = new char[end - start];
        mEditable.getChars(start, end, paragraph, 0);
        Bidi bidi = new Bidi(paragraph, 0, null, 0, paragraph.length, Bidi.DIRECTION_DEFAULT_LEFT_TO_RIGHT);
        return bidi.getLevelAt(offset - start) % 2 == 1;
    }

    private static void hideHandle(InputHandle handle) {
        if (handle != null) {
            handle.hide();
        }
    }

    public void hideCursor() {
        setCursorPos(0, 0, 0, 0, 0, 0);
    }

    void showCursorHandle() {
        holdCursorHandle();
        mCursorHandleWanted = true;
        postDelayed(mHideCursorHandle, CURSOR_HANDLE_STAYS_MS);
        updateCursorHandle();
    }

    // Under a finger the handle stays.
    void holdCursorHandle() {
        removeCallbacks(mHideCursorHandle);
    }

    private void hideCursorHandle() {
        holdCursorHandle();
        mCursorHandleWanted = false;
        hideHandle(mCursorHandle);
    }

    private void updateCursorHandle() {
        // In an empty text it only comes with the menu of a long press.
        if (mCursorHandlePlaced && mCursorHandleWanted && (mEditable.length() > 0 || hasActionMenu())) {
            mCursorHandle = updateHandle(mCursorHandle, InputHandle.CURSOR, mCursorHandleX, mCursorHandleY, false);
        } else {
            hideHandle(mCursorHandle);
        }
    }

    // numHandles: 0=hidden, 1=cursor handle, 2=selection handles
    public void setCursorPos(int leftX, int leftY, int rightX, int rightY, int cursorHeight, int numHandles) {
        int handleHeight = 0;
        mCursorHeight = cursorHeight;
        mCursorHandleX = leftX;
        mCursorHandleY = leftY;
        mCursorHandlePlaced = numHandles == 1;
        if (numHandles == 1) {
            updateCursorHandle();
            hideHandle(mLeftHandle);
            hideHandle(mRightHandle);
            if (leftX != -1 && mCursorHandle != null) {
                handleHeight = mCursorHandle.getHeight();
            }
        } else if (numHandles == 2) {
            hideCursorHandle();
            int start = Math.min(mEditable.getSelectionStart(), mEditable.getSelectionEnd());
            int end = Math.max(mEditable.getSelectionStart(), mEditable.getSelectionEnd());
            mLeftHandle = updateHandle(mLeftHandle, InputHandle.SELECTION_START, leftX, leftY, isRtlAt(start));
            if (leftX != -1) {
                handleHeight = mLeftHandle.getHeight();
            }
            mRightHandle = updateHandle(mRightHandle, InputHandle.SELECTION_END, rightX, rightY, isRtlAt(end - 1));
            if (rightX != -1) {
                handleHeight = mRightHandle.getHeight();
            }
            // While a finger drags one of them, the menu would come and go with each letter.
            if (!mActionMenuDeferred && !InputHandle.isHeld(mLeftHandle) && !InputHandle.isHeld(mRightHandle)) {
                showActionMenu();
            }
        } else {
            if (mCursorHandle != null) {
                handleHeight = mCursorHandle.getHeight();
            }
            hideCursorHandle();
            hideHandle(mLeftHandle);
            hideHandle(mRightHandle);
            finishActionMenu();
        }

        mSelectionRect.set(Math.min(leftX, rightX), Math.min(leftY, rightY) - cursorHeight,
                Math.max(leftX, rightX), Math.max(leftY, rightY) + handleHeight);
        if (mCurrentActionMode != null) {
            mCurrentActionMode.invalidateContentRect();
        }
    }

    int getCursorHeight() {
        return mCursorHeight;
    }

    private boolean hasHeldHandle() {
        return InputHandle.isHeld(mCursorHandle) || InputHandle.isHeld(mLeftHandle)
                || InputHandle.isHeld(mRightHandle);
    }

    // Whether the phone's own text fields let a finger feel each letter that a handle goes past.
    private static boolean ticksAtHandles() {
        Resources system = Resources.getSystem();
        int id = system.getIdentifier("config_enableHapticTextHandle", "bool", "android");
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1 && id != 0 && system.getBoolean(id);
    }

    // `screenX` is on the screen, and `lineBottom` in the window.
    @SuppressWarnings("deprecation")
    void magnify(float screenX, int lineBottom) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) {
            return;
        }
        if (mMagnifier == null) {
            // Only this constructor makes the one that Android's own text fields have.
            mMagnifier = new Magnifier(getRootView());
        }
        // Letters that are large enough to read don't fit into it.
        if (mCursorHeight > mMagnifier.getHeight() / mMagnifier.getZoom()) {
            hideMagnifier();
            return;
        }
        int[] window = new int[2];
        getRootView().getLocationOnScreen(window);
        mMagnifier.show(screenX - window[0], lineBottom - mCursorHeight / 2f);
        if (!mMagnifies) {
            mMagnifies = true;
            Choreographer.getInstance().postFrameCallback(mMagnifierFrame);
            SlintAndroidJavaHelper.holdTextCursor(true);
        }
    }

    private void updateMagnifier() {
        if (mMagnifies && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            mMagnifier.update();
            Choreographer.getInstance().postFrameCallback(mMagnifierFrame);
        }
    }

    void hideMagnifier() {
        if (mMagnifies && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            mMagnifies = false;
            Choreographer.getInstance().removeFrameCallback(mMagnifierFrame);
            mMagnifier.dismiss();
            SlintAndroidJavaHelper.holdTextCursor(false);
        }
    }

    public void setHandleColor(int color) {
        mHandleColor = color;
        for (InputHandle handle : new InputHandle[] { mCursorHandle, mLeftHandle, mRightHandle }) {
            if (handle != null) {
                handle.setHandleColor(color);
            }
        }
    }

    public void showActionMenu() {
        if (mCurrentActionMode != null) {
            mCurrentActionMode.invalidate();
            mCurrentActionMode.hide(0);
            return;
        }
        ActionMode.Callback2 action = new ActionMode.Callback2() {
            @Override
            public boolean onCreateActionMode(ActionMode mode, Menu menu) {
                mode.setTitle(null);
                mode.setSubtitle(null);
                mode.setTitleOptionalHint(true);
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                    menu.setGroupDividerEnabled(true);
                }

                final TypedArray a = getContext().obtainStyledAttributes(new int[] {
                        android.R.attr.actionModeCutDrawable,
                        android.R.attr.actionModeCopyDrawable,
                        android.R.attr.actionModePasteDrawable,
                        android.R.attr.actionModeSelectAllDrawable,
                });

                menu.add(Menu.FIRST, MENU_CUT, 0, android.R.string.cut)
                        .setAlphabeticShortcut('x')
                        .setIcon(a.getDrawable(0));
                menu.add(Menu.FIRST, MENU_COPY, 1, android.R.string.copy)
                        .setAlphabeticShortcut('c')
                        .setIcon(a.getDrawable(1));
                menu.add(Menu.FIRST, MENU_PASTE, 2, android.R.string.paste)
                        .setAlphabeticShortcut('v')
                        .setIcon(a.getDrawable(2));
                menu.add(Menu.FIRST, MENU_SELECT_ALL, 3, android.R.string.selectAll)
                        .setAlphabeticShortcut('a')
                        .setIcon(a.getDrawable(3));
                menu.add(Menu.FIRST, MENU_PASTE_AS_PLAIN_TEXT, 4, android.R.string.paste_as_plain_text);

                a.recycle();

                return true;
            }

            @Override
            public boolean onPrepareActionMode(ActionMode mode, Menu menu) {
                int selectionStart = Selection.getSelectionStart(mEditable);
                int selectionEnd = Selection.getSelectionEnd(mEditable);
                int start = Math.min(selectionStart, selectionEnd);
                int end = Math.max(selectionStart, selectionEnd);
                boolean hasSelection = start >= 0 && start != end;
                boolean editable = (mInputType & EditorInfo.TYPE_MASK_CLASS) != EditorInfo.TYPE_NULL;
                boolean password = (mInputType & EditorInfo.TYPE_MASK_VARIATION)
                        == EditorInfo.TYPE_TEXT_VARIATION_PASSWORD;
                ClipboardManager clipboard = getContext().getSystemService(ClipboardManager.class);
                menu.findItem(MENU_CUT).setVisible(hasSelection && editable && !password);
                menu.findItem(MENU_COPY).setVisible(hasSelection && !password);
                menu.findItem(MENU_PASTE).setVisible(editable && clipboard.hasPrimaryClip());
                menu.findItem(MENU_SELECT_ALL).setVisible(start > 0 || end < mEditable.length());
                menu.findItem(MENU_PASTE_AS_PLAIN_TEXT).setVisible(editable && canPasteAsPlainText());
                return true;
            }

            @Override
            public boolean onActionItemClicked(ActionMode mode, MenuItem item) {
                SlintAndroidJavaHelper.popupMenuAction(item.getItemId());
                mode.finish();
                return true;
            }

            @Override
            public void onDestroyActionMode(ActionMode action) {
                mCurrentActionMode = null;
            }

            // Introduced in API level 23
            @Override
            public void onGetContentRect(ActionMode mode, View view, Rect outRect) {
                // The selection rect is in window coordinates, Android expects it relative to the
                // view, which sits below the status bar unless the window is edge-to-edge.
                int[] location = new int[2];
                view.getLocationInWindow(location);
                outRect.set(mSelectionRect);
                outRect.offset(-location[0], -location[1]);
            }
        };
        mCurrentActionMode = startActionMode(action, ActionMode.TYPE_FLOATING);
    }

    // As TextView.canPasteAsPlainText, for a text that keeps the formatting of what is pasted.
    boolean canPasteAsPlainText() {
        ClipDescription clip = mKeepsFormatting
                ? getContext().getSystemService(ClipboardManager.class).getPrimaryClipDescription()
                : null;
        if (clip == null) {
            return false;
        }
        return clip.hasMimeType(ClipDescription.MIMETYPE_TEXT_HTML)
                || (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && clip.isStyledText()
                        && clip.hasMimeType(ClipDescription.MIMETYPE_TEXT_PLAIN));
    }

    void deferActionMenu(boolean deferred) {
        mActionMenuDeferred = deferred;
        if (deferred) {
            finishActionMenu();
            performHapticFeedback(HapticFeedbackConstants.LONG_PRESS);
        }
    }

    void finishActionMenu() {
        if (mCurrentActionMode != null) {
            mCurrentActionMode.finish();
            mCurrentActionMode = null;
        }
    }

    boolean hasActionMenu() {
        return mCurrentActionMode != null;
    }

    int getCursorOffset() {
        return mEditable.getSelectionEnd();
    }
}

public class SlintAndroidJavaHelper {
    private final Activity mActivity;
    private final SlintInputView mInputView;

    public SlintAndroidJavaHelper(Activity activity) {
        mActivity = activity;
        mInputView = new SlintInputView(activity);
        mActivity.runOnUiThread(this::attachInputView);
    }

    private void attachInputView() {
        FrameLayout.LayoutParams params = new FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT);
        mActivity.addContentView(mInputView, params);
        View rootView = rootView();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            InsetsListener listener = new InsetsListener();
            rootView.setOnApplyWindowInsetsListener(listener);
            // Attach the IME animation callback to the input view rather than the
            // decor root: some OEM ROMs fail to render the IME surface when an
            // animation callback is installed on the window's root view.
            mInputView.setWindowInsetsAnimationCallback(listener);
        } else {
            rootView.getViewTreeObserver().addOnGlobalLayoutListener(this::dispatchLayoutInsets);
        }
        // On API 34+, Back arrives via OnBackInvokedDispatcher; forward
        // it into Slint's key-event pipeline.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            mActivity.getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT, SlintAndroidJavaHelper::onBackInvoked);
        }
    }

    private View rootView() {
        return mActivity.getWindow().getDecorView().getRootView();
    }

    private static void sendInsets(Rect window, Rect safeArea, Rect keyboard) {
        setInsets(
                window.top, window.left, window.bottom, window.right,
                safeArea.top, safeArea.left, safeArea.bottom, safeArea.right,
                keyboard.top, keyboard.left, keyboard.bottom, keyboard.right);
    }

    private static Rect safeArea(WindowInsets insets) {
        Insets safeArea = Insets.max(
                insets.getInsets(WindowInsets.Type.systemBars()),
                insets.getInsets(WindowInsets.Type.displayCutout()));
        return new Rect(safeArea.left, safeArea.top, safeArea.right, safeArea.bottom);
    }

    /**
     * Android reports the insets as they will be after an animation before its first
     * step, and Slint's own thread can draw a frame with them. So they wait until the
     * animation has run.
     *
     * Adapted from InsetsListener in Compose's WindowInsets.android.kt, Copyright 2022
     * The Android Open Source Project, licensed under the Apache License, Version 2.0.
     */
    private final class InsetsListener extends WindowInsetsAnimation.Callback
            implements View.OnApplyWindowInsetsListener, Runnable {
        // An animation is about to start, and the next insets are its end.
        private boolean mPrepared;
        // The types of insets that move.
        private int mRunning;
        private WindowInsets mLastInsets;

        InsetsListener() {
            super(DISPATCH_MODE_CONTINUE_ON_SUBTREE);
        }

        @Override
        public WindowInsets onApplyWindowInsets(View view, WindowInsets insets) {
            mLastInsets = insets;
            if (mPrepared) {
                // Android 11 doesn't tell of an animation that is cancelled before its start.
                if (Build.VERSION.SDK_INT == Build.VERSION_CODES.R) {
                    view.post(this);
                }
            } else if (mRunning == 0) {
                dispatchInsets(insets);
            }
            return insets;
        }

        @Override
        public void run() {
            if (mPrepared && Build.VERSION.SDK_INT == Build.VERSION_CODES.R) {
                mPrepared = false;
                mRunning = 0;
            }
            if (!mPrepared && mRunning == 0 && mLastInsets != null) {
                dispatchInsets(mLastInsets);
            }
        }

        @Override
        public void onPrepare(WindowInsetsAnimation animation) {
            mPrepared = true;
        }

        @Override
        public WindowInsetsAnimation.Bounds onStart(WindowInsetsAnimation animation,
                WindowInsetsAnimation.Bounds bounds) {
            mPrepared = false;
            if (animation.getDurationMillis() != 0) {
                mRunning |= animation.getTypeMask();
            }
            return bounds;
        }

        @Override
        public WindowInsets onProgress(WindowInsets insets, List<WindowInsetsAnimation> runningAnimations) {
            return dispatchInsets(insets);
        }

        @Override
        public void onEnd(WindowInsetsAnimation animation) {
            mPrepared = false;
            mRunning &= ~animation.getTypeMask();
            // A swipe for Back that is given up ends with the insets of a closed keyboard
            // still held back. The layout that Android has asked for by now brings those of
            // the open one, and comes before a posted message.
            mInputView.post(this);
        }
    }

    private WindowInsets dispatchInsets(WindowInsets insets) {
        // The listener-supplied `insets` reflects what reaches the decor view
        // AFTER any ancestor has consumed insets, so in edge-to-edge mode the
        // system bars and the display cutout often arrive as zero. Read those
        // from the WindowManager instead, which always returns the unconsumed
        // values. The IME inset still comes from the listener stream so
        // keyboard show/hide animates.
        WindowMetrics metrics = mActivity.getWindowManager().getCurrentWindowMetrics();
        Insets keyboard = insets.getInsets(WindowInsets.Type.ime());
        sendInsets(metrics.getBounds(), safeArea(metrics.getWindowInsets()),
                new Rect(keyboard.left, keyboard.top, keyboard.right, keyboard.bottom));
        return insets;
    }

    private void dispatchLayoutInsets() {
        Rect windowRect = get_view_rect();
        Rect safeArea = get_safe_area();

        // This is only an approximation, because SDK level < 30 doesn't provide
        // a way to get the keyboard area directly.
        Rect visibleRect = new Rect();
        rootView().getWindowVisibleDisplayFrame(visibleRect);
        int top = windowRect.top - visibleRect.top;
        int left = windowRect.left - visibleRect.left;
        int bottom = windowRect.bottom - visibleRect.bottom;
        int right = windowRect.right - visibleRect.right;

        // only take the largest value (it's probably always going to be bottom)
        Rect keyboard = new Rect();
        if (bottom >= Math.max(left, Math.max(top, right))) {
            keyboard.bottom = bottom;
        } else if (left >= Math.max(top, right)) {
            keyboard.left = left;
        } else if (top >= right) {
            keyboard.top = top;
        } else {
            keyboard.right = right;
        }
        // The system's bars alone are no keyboard.
        if (keyboard.left <= safeArea.left && keyboard.top <= safeArea.top && keyboard.right <= safeArea.right
                && keyboard.bottom <= safeArea.bottom) {
            keyboard.setEmpty();
        }

        sendInsets(windowRect, safeArea, keyboard);
    }

    public void show_keyboard() {
        mActivity.runOnUiThread(() -> {
            mInputView.setKeyboardWanted(true);
            mInputView.requestFocus();
            mActivity.getSystemService(InputMethodManager.class).showSoftInput(mInputView, 0);
        });
    }

    // Connects a hardware keyboard's input method, and leaves the keyboard on the screen closed.
    public void focus_input_view() {
        mActivity.runOnUiThread(() -> {
            mInputView.setKeyboardWanted(true);
            mInputView.requestFocus();
        });
    }

    public void hide_keyboard() {
        mActivity.runOnUiThread(() -> {
            mActivity.getSystemService(InputMethodManager.class)
                    .hideSoftInputFromWindow(mInputView.getWindowToken(), 0);
            mInputView.setKeyboardWanted(false);
            mInputView.clearFocus();
            mInputView.hideCursor();
        });
    }

    public void hide_cursor_handles() {
        mActivity.runOnUiThread(() -> mInputView.hideCursor());
    }

    // Called from Rust when an OnBackInvokedCallback fires and Slint's key
    // dispatch reports the Back key as unhandled — preserves the legacy
    // Back-closes-the-activity default.
    public void finish_activity() {
        mActivity.runOnUiThread(mActivity::finish);
    }

    public static native void updateText(String text, int cursorPosition, int anchorPosition, boolean textChanged);

    public static native void inputMethodKeyEvent(int keyCode, int unicodeChar, int action, int repeatCount);

    public static native void setNightMode(int nightMode);

    public static native void setFontScale(float fontScale);

    public static native void onBackInvoked();

    public static native void moveCursorHandle(int id, int posX, int posY);

    public static native void holdTextCursor(boolean holds);

    public static native void popupMenuAction(int id);

    public static native void setInsets(int windowTop, int windowLeft, int windowBottom, int windowRight,
            int safeAreaTop, int safeAreaLeft, int safeAreaBottom, int safeAreaRight,
            int keyboardTop, int keyboardLeft, int keyboardBottom, int keyboardRight);

    public void set_imm_data(String text, int cursorPosition, int anchorPosition, int preeditStart, int preeditEnd,
            int curX, int curY, int anchorX, int anchorY, int cursorHeight, int inputType, boolean search,
            boolean keepsFormatting, boolean showCursorHandles, boolean newClient, boolean updateEditingState) {
        mActivity.runOnUiThread(() -> {
            if (newClient) {
                mInputView.setTextInputClient(inputType);
                mInputView.setImeAction(search ? EditorInfo.IME_ACTION_SEARCH : EditorInfo.IME_ACTION_UNSPECIFIED);
            }
            mInputView.setKeepsFormatting(keepsFormatting);
            if (updateEditingState) {
                // Android's selection start is the anchor, and its end is the cursor.
                mInputView.setTextInputEditingState(
                        new SlintInputView.EditState(text, anchorPosition, cursorPosition, preeditStart, preeditEnd));
            }
            int numHandles = 0;
            if (showCursorHandles) {
                numHandles = cursorPosition == anchorPosition ? 1 : 2;
            }
            if (cursorPosition < anchorPosition) {
                mInputView.setCursorPos(curX, curY, anchorX, anchorY, cursorHeight, numHandles);
            } else {
                mInputView.setCursorPos(anchorX, anchorY, curX, curY, cursorHeight, numHandles);
            }
        });
    }

    public void set_handle_color(int color) {
        mActivity.runOnUiThread(() -> mInputView.setHandleColor(color));
    }

    // Uses dark system bar icons when `light` is true, light ones otherwise.
    public void set_light_system_bars(boolean light) {
        mActivity.runOnUiThread(() -> {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                int mask = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                        | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                mActivity.getWindow().getInsetsController().setSystemBarsAppearance(light ? mask : 0, mask);
                return;
            }
            int flags = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                flags |= View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
            }
            View decorView = mActivity.getWindow().getDecorView();
            int visibility = decorView.getSystemUiVisibility();
            decorView.setSystemUiVisibility(light ? visibility | flags : visibility & ~flags);
        });
    }

    public int color_scheme() {
        return mActivity.getResources().getConfiguration().uiMode & Configuration.UI_MODE_NIGHT_MASK;
    }

    public float font_scale() {
        return mActivity.getResources().getConfiguration().fontScale;
    }

    public float horizontal_scroll_factor() {
        return ViewConfiguration.get(mActivity).getScaledHorizontalScrollFactor();
    }

    public float vertical_scroll_factor() {
        return ViewConfiguration.get(mActivity).getScaledVerticalScrollFactor();
    }

    public boolean animators_enabled() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            return ValueAnimator.areAnimatorsEnabled();
        }
        return Settings.Global.getFloat(mActivity.getContentResolver(), Settings.Global.ANIMATOR_DURATION_SCALE, 1.0f) != 0;
    }

    public int accent_color() {
        TypedArray a = mActivity.getTheme().obtainStyledAttributes(new int[] { android.R.attr.colorAccent });
        int color = a.getColor(0, 0);
        a.recycle();
        return color;
    }

    // Get the size of the window
    public Rect get_view_rect() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            // On Android 11 and above, we can get the window bounds directly
            return mActivity.getWindowManager().getCurrentWindowMetrics().getBounds();
        }
        View rootView = rootView();
        return new Rect(rootView.getLeft(), rootView.getTop(), rootView.getRight(), rootView.getBottom());
    }

    // On SDK level < 30, returns the inset for the safe area and the keyboard.
    // On SDK level >= 30, returns the inset for the safe area only.
    public Rect get_safe_area() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            return safeArea(mActivity.getWindowManager().getCurrentWindowMetrics().getWindowInsets());
        }
        // Note: `View.getRootWindowInsets` requires API level 23 or above
        WindowInsets insets = rootView().getRootWindowInsets();
        if (insets == null) {
            return new Rect();
        }
        return new Rect(
                insets.getStableInsetLeft(),
                insets.getStableInsetTop(),
                insets.getStableInsetRight(),
                insets.getStableInsetBottom());
    }

    public void show_action_menu() {
        mActivity.runOnUiThread(mInputView::showActionMenu);
    }

    public void defer_action_menu(boolean deferred) {
        mActivity.runOnUiThread(() -> mInputView.deferActionMenu(deferred));
    }

    public void hide_action_menu() {
        mActivity.runOnUiThread(mInputView::finishActionMenu);
    }

    public void show_cursor_handle() {
        mActivity.runOnUiThread(mInputView::showCursorHandle);
    }

    public void clear_text_input_client() {
        mActivity.runOnUiThread(mInputView::clearTextInputClient);
    }

    public String get_clipboard() {
        FutureTask<String> future = new FutureTask<>(() -> {
            ClipData clip = mActivity.getSystemService(ClipboardManager.class).getPrimaryClip();
            if (clip == null || clip.getItemCount() == 0) {
                return null;
            }
            CharSequence text = clip.getItemAt(0).coerceToText(mActivity);
            return text == null ? null : text.toString();
        });

        mActivity.runOnUiThread(future);
        try {
            return future.get();
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return null;
        } catch (ExecutionException e) {
            Log.w("slint", "Failed to read the clipboard", e.getCause());
            return null;
        }
    }

    public void set_clipboard(String text) {
        mActivity.runOnUiThread(() -> {
            try {
                mActivity.getSystemService(ClipboardManager.class)
                        .setPrimaryClip(ClipData.newPlainText(null, text));
            } catch (RuntimeException e) {
                // It is more than Android passes between apps.
                Log.w("slint", "Failed to copy to the clipboard", e);
            }
        });
    }
}
