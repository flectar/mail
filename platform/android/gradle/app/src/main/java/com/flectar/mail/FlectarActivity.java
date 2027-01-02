package com.flectar.mail;

import java.io.File;
import android.app.NativeActivity;
import android.content.Intent;
import android.content.IntentSender;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.Signature;
import android.graphics.Color;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.PowerManager;
import android.provider.Settings;
import android.util.Base64;
import android.util.Log;
import android.view.Choreographer;
import android.view.HapticFeedbackConstants;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowManager;
import android.widget.Magnifier;

import com.google.android.gms.auth.api.identity.AuthorizationRequest;
import com.google.android.gms.auth.api.identity.AuthorizationResult;
import com.google.android.gms.auth.api.identity.Identity;
import com.google.android.gms.common.api.ApiException;

import java.util.ArrayList;
import java.util.List;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;

/** NativeActivity host plus the supported Google AuthorizationClient bridge. */
public final class FlectarActivity extends NativeActivity {
    static {
        // FlectarApplication has loaded the app's library by now, in the
        // look to start in. Only a process that Android started without it
        // loads one here.
        FlectarApplication.loadIfNone();
    }

    private static native void nativeSuspendPdfPreview();
    private static native void nativeTrimMemory(int level, int sdk);
    private static native void nativeResumed();
    private static native void nativePaused();
    private static native void nativeNotificationOpened(String request);
    private static native void nativeNotificationPermissionAnswered();

    /**
     * The app is in front of the user: what came while it wasn't running is
     * no news for a check in the background, and with an account set up it is
     * the moment to ask for permission to notify.
     */
    @Override
    protected void onResume() {
        super.onResume();
        nativeResumed();
    }

    /** Mail on screen no longer counts as seen once the app leaves the front. */
    @Override
    protected void onPause() {
        dismissMagnifierNow();
        nativePaused();
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        dismissMagnifierNow();
        selectionMagnifier = null;
        // NativeActivity waits here until Rust has closed the window.
        super.onDestroy();
        FlectarApplication.windowClosed(getApplicationContext());
    }

    /** A tap on a new-mail notification, which opens what it is about. */
    private static void openNotification(Intent intent) {
        String request = Notifications.request(intent);
        if (request != null) {
            nativeNotificationOpened(request);
        }
    }

    private static final int NOTIFICATION_PERMISSION_REQUEST = 0xF1A5;

    /** Called from Rust: ask the user to allow notifications. */
    public void askNotificationPermission() {
        runOnUiThread(() -> {
            Notifications.markAsked(this);
            if (Build.VERSION.SDK_INT >= 33) {
                requestPermissions(
                        new String[] {android.Manifest.permission.POST_NOTIFICATIONS},
                        NOTIFICATION_PERMISSION_REQUEST);
            } else {
                // Allowed unless turned off in Settings, which isn't asked.
                nativeNotificationPermissionAnswered();
            }
        });
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(requestCode, permissions, results);
        if (requestCode == NOTIFICATION_PERMISSION_REQUEST) {
            nativeNotificationPermissionAnswered();
        }
    }

    @Override
    public void startActivityForResult(Intent intent, int requestCode, Bundle options) {
        LauncherIconChoice.openingOwnScreen();
        try {
            super.startActivityForResult(intent, requestCode, options);
        } catch (RuntimeException error) {
            LauncherIconChoice.inFront();
            throw error;
        }
    }

    @Override
    public void startIntentSenderForResult(IntentSender intent, int requestCode,
            Intent fillInIntent, int flagsMask, int flagsValues, int extraFlags, Bundle options)
            throws IntentSender.SendIntentException {
        LauncherIconChoice.openingOwnScreen();
        try {
            super.startIntentSenderForResult(intent, requestCode, fillInIntent, flagsMask,
                    flagsValues, extraFlags, options);
        } catch (IntentSender.SendIntentException | RuntimeException error) {
            LauncherIconChoice.inFront();
            throw error;
        }
    }

    @Override
    protected void onStart() {
        super.onStart();
        LauncherIconChoice.inFront();
    }

    @Override
    protected void onStop() {
        String icon = LauncherIconChoice.takeOnStop(
                getSystemService(PowerManager.class).isInteractive());
        if (icon != null) {
            try {
                LauncherIcons.choose(this, icon);
            } catch (RuntimeException error) {
                Log.e("flectar-mail", "could not change the launcher icon", error);
            }
        }
        nativeSuspendPdfPreview();
        super.onStop();
    }

    /**
     * NativeActivity forwards only onLowMemory, which Android 14 no longer
     * sends. Rust maps the trim level, for this API level, to the memory it
     * releases. Releases that still send onLowMemory also send
     * TRIM_MEMORY_COMPLETE.
     */
    @Override
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        nativeTrimMemory(level, Build.VERSION.SDK_INT);
    }

    /** Called from Rust with the icon chosen in Settings (LauncherIconChoice). */
    public void setLauncherIcon(String icon) {
        LauncherIconChoice.choose(icon);
    }

    /**
     * Called from Rust for the Reduce motion setting. Remove animations, in
     * the accessibility settings, sets every animation scale to 0.
     */
    public boolean animationsRemoved() {
        return Settings.Global.getFloat(getContentResolver(),
                Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f;
    }

    /**
     * Called from Rust as a finger moves a message's row aside. A swipe from
     * the window's left or right side is Android's own Back, unless Android
     * has buttons for it.
     *
     * @param x where the finger went down, in pixels from the window's left
     */
    @SuppressWarnings("deprecation")
    public boolean takesSwipeFrom(float x) {
        View window = getWindow().getDecorView();
        WindowInsets insets = window.getRootWindowInsets();
        if (Build.VERSION.SDK_INT < 29 || insets == null) {
            return false;
        }
        Insets sides = Build.VERSION.SDK_INT < 30
                ? insets.getSystemGestureInsets()
                : insets.getInsets(WindowInsets.Type.systemGestures());
        return x < sides.left || x >= window.getWidth() - sides.right;
    }

    /**
     * Called from Rust as the bar at the end of the screen changes. Android
     * has nothing to tap there with its gestures, only a line. Asks where
     * Slint takes the bar's height from, so that the two agree.
     */
    @SuppressWarnings("deprecation")
    public boolean navigationHasButtons() {
        if (Build.VERSION.SDK_INT >= 30) {
            WindowInsets insets =
                    getWindowManager().getCurrentWindowMetrics().getWindowInsets();
            return insets.getInsets(WindowInsets.Type.tappableElement()).bottom > 0;
        }
        WindowInsets insets = getWindow().getDecorView().getRootWindowInsets();
        return Build.VERSION.SDK_INT < 29 || insets == null
                || insets.getTappableElementInsets().bottom > 0;
    }

    /**
     * Called from Rust as something answers the finger on it. Android lets
     * the finger feel that, if the user has it so.
     *
     * @param what 0 if it was held, 1 if letting go would act now, and 2 if it
     *     no longer would
     */
    public void feel(int what) {
        int feedback;
        if (what == 0) {
            feedback = HapticFeedbackConstants.LONG_PRESS;
        } else if (Build.VERSION.SDK_INT >= 34) {
            feedback = what == 1 ? HapticFeedbackConstants.GESTURE_THRESHOLD_ACTIVATE
                    : HapticFeedbackConstants.GESTURE_THRESHOLD_DEACTIVATE;
        } else {
            // What AndroidX takes in their place.
            feedback = what == 1 ? HapticFeedbackConstants.CONTEXT_CLICK
                    : HapticFeedbackConstants.CLOCK_TICK;
        }
        runOnUiThread(() -> getWindow().getDecorView().performHapticFeedback(feedback));
    }

    private static final String WINDOW_PREFERENCES = "window";
    private static final String HIDDEN_FROM_SCREEN_SHARING = "hiddenFromScreenSharing";

    /**
     * Called from Rust for the Hide from screen sharing setting, which is
     * kept here too, as Rust reads its own after the window is there.
     */
    public boolean hideFromScreenSharing(boolean hidden, boolean keep) {
        if (keep) {
            getSharedPreferences(WINDOW_PREFERENCES, MODE_PRIVATE).edit()
                    .putBoolean(HIDDEN_FROM_SCREEN_SHARING, hidden).apply();
        }
        runOnUiThread(() -> setSecure(hidden));
        return true;
    }

    private void setSecure(boolean secure) {
        getWindow().setFlags(secure ? WindowManager.LayoutParams.FLAG_SECURE : 0,
                WindowManager.LayoutParams.FLAG_SECURE);
    }

    private Magnifier selectionMagnifier;
    private boolean magnifierShown;
    private final Choreographer.FrameCallback magnifierFrameCallback = frameTimeNanos -> {
        if (!magnifierShown || Build.VERSION.SDK_INT < 28 || selectionMagnifier == null
                || isFinishing() || isDestroyed()) {
            magnifierShown = false;
            return;
        }
        selectionMagnifier.update();
        Choreographer.getInstance().postFrameCallback(this.magnifierFrameCallback);
    };

    private void dismissMagnifierNow() {
        magnifierShown = false;
        Choreographer.getInstance().removeFrameCallback(magnifierFrameCallback);
        if (Build.VERSION.SDK_INT >= 28 && selectionMagnifier != null) {
            selectionMagnifier.dismiss();
        }
    }

    /** Called from Rust while dragging a text selection handle or long-press drag. */
    @SuppressWarnings("deprecation")
    public void showMagnifier(float xPx, float yPx) {
        if (Build.VERSION.SDK_INT < 28) {
            return;
        }
        runOnUiThread(() -> {
            if (isFinishing() || isDestroyed() || getWindow() == null) {
                return;
            }
            View view = getWindow().getDecorView();
            if (view == null || !view.isAttachedToWindow()) {
                return;
            }
            if (selectionMagnifier == null) {
                // Uses the platform's themed magnifier style across all API 28+ versions,
                // matching TextView's standard loupe.
                selectionMagnifier = new Magnifier(view);
            }
            selectionMagnifier.show(xPx, yPx);
            if (!magnifierShown) {
                magnifierShown = true;
                Choreographer.getInstance().postFrameCallback(magnifierFrameCallback);
            }
        });
    }

    /** Called from Rust when a touch text selection drag ends. */
    public void dismissMagnifier() {
        if (Build.VERSION.SDK_INT < 28) {
            return;
        }
        runOnUiThread(this::dismissMagnifierNow);
    }

    private static final int FILE_DOCUMENT_REQUEST = 0xF11E;
    // One document is copied for the Files pane, whose transfers stop here.
    // Several are bounded by the free space alone, which a copy never takes
    // below the reserve.
    private static final long SINGLE_DOCUMENT_LIMIT = 512L * 1024 * 1024;
    private static final long FREE_SPACE_RESERVE = 64L * 1024 * 1024;
    private long pendingDocumentRequest = -1;
    private String pendingDocumentExport = "";
    // Above zero, the request takes up to this many documents.
    private int pendingDocumentLimit = 0;
    // Imported copies take generated names. Each result carries the name the
    // provider reports alongside, which Rust validates before using it.
    private static native void nativeDocumentResult(long requestId, String path, String name, String error);
    private static native void nativeDocumentsResult(long requestId, String[] paths, String[] names, String error);
    private static native boolean nativeDocumentRequestActive(long requestId);

    public void cancelDocumentRequest(long requestId) {
        runOnUiThread(() -> {
            if (pendingDocumentRequest == requestId) {
                // Retain the request ID until its result arrives. Reusing the
                // activity result code earlier could misroute a late result.
                finishActivity(FILE_DOCUMENT_REQUEST);
            }
        });
    }

    public void releaseImportedDocument(String path) {
        try {
            File root=new File(getCacheDir(),"file-imports").getCanonicalFile();
            File file=new File(path).getCanonicalFile();
            if(root.equals(file.getParentFile()) && file.isFile())file.delete();
        } catch(java.io.IOException ignored) { }
    }
    public void chooseDocument(long requestId, String exportPath, String name) {
        runOnUiThread(() -> {
            if (!nativeDocumentRequestActive(requestId)) return;
            if (pendingDocumentRequest >= 0) {nativeDocumentResult(requestId, "", "", "Another document picker is open."); return;}
            pendingDocumentRequest = requestId;
            pendingDocumentExport = exportPath;
            pendingDocumentLimit = 0;
            Intent intent = new Intent(exportPath.isEmpty() ? Intent.ACTION_OPEN_DOCUMENT : Intent.ACTION_CREATE_DOCUMENT);
            intent.addCategory(Intent.CATEGORY_OPENABLE);
            intent.setType(exportPath.isEmpty() ? "*/*" : "application/octet-stream");
            if (!exportPath.isEmpty()) intent.putExtra(Intent.EXTRA_TITLE, name);
            try {startActivityForResult(intent, FILE_DOCUMENT_REQUEST);}
            catch (RuntimeException error) {pendingDocumentRequest=-1;pendingDocumentExport="";nativeDocumentResult(requestId,"","","Could not open the system document picker.");}
        });
    }

    /** Several documents for one action, as many as {@code limit}. */
    public void chooseDocuments(long requestId, int limit) {
        runOnUiThread(() -> {
            if (!nativeDocumentRequestActive(requestId)) return;
            if (pendingDocumentRequest >= 0) {nativeDocumentsResult(requestId, new String[0], new String[0], "Another document picker is open."); return;}
            pendingDocumentRequest = requestId;
            pendingDocumentExport = "";
            pendingDocumentLimit = Math.max(1, limit);
            Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
            intent.addCategory(Intent.CATEGORY_OPENABLE);
            intent.setType("*/*");
            intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
            try {startActivityForResult(intent, FILE_DOCUMENT_REQUEST);}
            catch (RuntimeException error) {pendingDocumentRequest=-1;pendingDocumentLimit=0;nativeDocumentsResult(requestId,new String[0],new String[0],"Could not open the system document picker.");}
        });
    }

    private static void deliverDocuments(long id,int limit,List<String> paths,List<String> names,String error) {
        if(limit>0)nativeDocumentsResult(id,paths.toArray(new String[0]),names.toArray(new String[0]),error);
        else nativeDocumentResult(id,paths.isEmpty()?"":paths.get(0),names.isEmpty()?"":names.get(0),error);
    }
    private static void deliverDocuments(long id,int limit,String error) {
        deliverDocuments(id,limit,new ArrayList<>(),new ArrayList<>(),error);
    }

    private void finishDocument(int resultCode, Intent data) {
        final long id=pendingDocumentRequest;
        final String exportPath=pendingDocumentExport;
        final int limit=pendingDocumentLimit;
        pendingDocumentRequest=-1;pendingDocumentExport="";pendingDocumentLimit=0;
        if(id<0)return;
        final List<Uri> uris=new ArrayList<>();
        if(resultCode==RESULT_OK&&data!=null) {
            android.content.ClipData clip=exportPath.isEmpty()?data.getClipData():null;
            if(clip!=null){for(int i=0;i<clip.getItemCount();i++){Uri uri=clip.getItemAt(i).getUri();if(uri!=null)uris.add(uri);}}
            else if(data.getData()!=null)uris.add(data.getData());
        }
        if(uris.isEmpty()){deliverDocuments(id,limit,"");return;}
        if(uris.size()>Math.max(1,limit)){deliverDocuments(id,limit,"Choose at most "+Math.max(1,limit)+" files.");return;}
        if(!exportPath.isEmpty()){exportDocument(id,exportPath,uris.get(0));return;}
        new Thread(() -> {
            List<java.io.File> copies=new ArrayList<>();
            try {
                long maxBytes=limit>0?Long.MAX_VALUE:SINGLE_DOCUMENT_LIMIT;
                long known=0;
                for(Uri uri:uris)known+=Math.max(0,documentSize(uri));
                if(known>maxBytes)throw new java.io.IOException("File exceeds the transfer limit");
                if(known+FREE_SPACE_RESERVE>getCacheDir().getUsableSpace())throw new java.io.IOException("There is not enough free space on this device.");
                java.io.File dir=new java.io.File(getCacheDir(),"file-imports");
                if(!dir.mkdirs()&&!dir.isDirectory())throw new java.io.IOException("Cannot create import directory");
                List<String> paths=new ArrayList<>();
                List<String> names=new ArrayList<>();
                for(Uri uri:uris) {
                    if(!nativeDocumentRequestActive(id))throw new java.io.IOException("Document transfer cancelled");
                    // The provider's name never names a file here.
                    java.io.File imported=new java.io.File(dir,java.util.UUID.randomUUID().toString());
                    copies.add(imported);
                    String name=documentName(uri);
                    try(java.io.InputStream in=getContentResolver().openInputStream(uri);java.io.OutputStream out=new java.io.FileOutputStream(imported)) {copyDocument(id,in,out,maxBytes,true);}
                    paths.add(imported.getAbsolutePath());
                    names.add(name);
                }
                deliverDocuments(id,limit,paths,names,"");
            } catch(Exception error) {
                for(java.io.File copy:copies)copy.delete();
                deliverDocuments(id,limit,"The document could not be transferred: "+error.getMessage());
            }
        },"flectar-documents").start();
    }
    /**
     * Called from Rust: copy the files another app shared. Those that can't be
     * read are left out.
     */
    public void copyShared(long requestId, String[] files, int limit) {
        List<Uri> uris = new ArrayList<>();
        for (String file : files) {
            Uri uri = Uri.parse(file);
            if (uris.size() < limit && Incoming.readable(this, uri)) uris.add(uri);
        }
        SharedCopies.start(this, uris, SharedCopies.PATIENCE_MS, new SharedCopies.Request() {
            @Override
            public boolean active() {
                return nativeDocumentRequestActive(requestId);
            }

            @Override
            public void done(List<String> paths, List<String> names, String error) {
                deliverDocuments(requestId, limit, paths, names, error);
            }
        });
    }

    private void exportDocument(long id,String exportPath,Uri uri) {
        new Thread(() -> {
            try {
                if (!nativeDocumentRequestActive(id)) throw new java.io.IOException("Document transfer cancelled");
                java.io.File source=new java.io.File(exportPath).getCanonicalFile();
                // Only private application paths supplied by our Rust host.
                if(!source.toPath().startsWith(getCacheDir().getCanonicalFile().toPath()) && !source.toPath().startsWith(getFilesDir().getCanonicalFile().toPath()))throw new java.io.IOException("Invalid export source");
                try(java.io.InputStream in=new java.io.FileInputStream(source);java.io.OutputStream out=getContentResolver().openOutputStream(uri,"w")){copyDocument(id,in,out,Long.MAX_VALUE,false);}
                nativeDocumentResult(id,exportPath,"","");
            } catch(Exception error) {
                try {android.provider.DocumentsContract.deleteDocument(getContentResolver(),uri);} catch(Exception ignored) {}
                nativeDocumentResult(id,"","","The document could not be transferred: "+error.getMessage());
            }
        },"flectar-documents").start();
    }
    /** The name the provider reports, or an empty one when it reports none. */
    private String documentName(Uri uri) {
        try(android.database.Cursor cursor=getContentResolver().query(uri,new String[]{android.provider.OpenableColumns.DISPLAY_NAME},null,null,null)) {
            if(cursor!=null&&cursor.moveToFirst()&&!cursor.isNull(0))return cursor.getString(0);
        } catch(RuntimeException ignored) { }
        return "";
    }
    /** The size the provider reports, or -1 when it reports none. */
    private long documentSize(Uri uri) {
        try(android.database.Cursor cursor=getContentResolver().query(uri,new String[]{android.provider.OpenableColumns.SIZE},null,null,null)) {
            if(cursor!=null&&cursor.moveToFirst()&&!cursor.isNull(0))return cursor.getLong(0);
        } catch(RuntimeException ignored) { }
        return -1;
    }
    private void copyDocument(long id,java.io.InputStream in,java.io.OutputStream out,long maxBytes,boolean importing) throws java.io.IOException {
        if(in==null||out==null)throw new java.io.IOException("Document provider did not open a stream");
        byte[] buffer=new byte[65536];long total=0;long checked=0;int count;
        while((count=in.read(buffer))!=-1){
            if(!nativeDocumentRequestActive(id))throw new java.io.IOException("Document transfer cancelled");
            total+=count;
            if(total>maxBytes)throw new java.io.IOException("File exceeds the transfer limit");
            // Providers may report no size, or a wrong one.
            if(importing&&total-checked>=16L*1024*1024){checked=total;if(getCacheDir().getUsableSpace()<FREE_SPACE_RESERVE)throw new java.io.IOException("There is not enough free space on this device.");}
            out.write(buffer,0,count);
        }
        if(!nativeDocumentRequestActive(id))throw new java.io.IOException("Document transfer cancelled");
        out.flush();
    }

    private static final int GOOGLE_AUTHORIZATION_REQUEST = 0xF1EC;
    private long pendingGoogleRequest = -1;

    private static native void nativeGoogleAuthorizationResult(
            long requestId,
            String accessToken,
            long expiresInSeconds,
            String error);

    private static native void nativeMicrosoftRedirect(String redirectUri);

    @Override
    @SuppressWarnings("deprecation")
    protected void onCreate(Bundle savedInstanceState) {
        FlectarApplication.windowOpened();
        SharedCopies.sweep(this);
        PrintJob.sweep(this);
        super.onCreate(savedInstanceState);
        // Before the first picture, also of an activity made again.
        setSecure(getSharedPreferences(WINDOW_PREFERENCES, MODE_PRIVATE)
                .getBoolean(HIDDEN_FROM_SCREEN_SHARING, false));
        if (Build.VERSION.SDK_INT >= 35) {
            // Without a color for their bar, Android colors its buttons for
            // the light background of the theme, on a dark page too.
            getWindow().setNavigationBarColor(Color.TRANSPARENT);
        }
        if (savedInstanceState != null) {
            pendingDocumentRequest=savedInstanceState.getLong("pendingDocumentRequest",-1);
            pendingDocumentExport=savedInstanceState.getString("pendingDocumentExport","");
            pendingGoogleRequest = savedInstanceState.getLong("pendingGoogleRequest", -1);
        } else {
            // Rust keeps the tap until the mail store opens, and so what
            // another app asks to write. An activity made again has a saved
            // state, and both have been opened.
            openIntent(getIntent());
        }
    }

    @Override
    protected void onSaveInstanceState(Bundle state) {
        state.putLong("pendingDocumentRequest",pendingDocumentRequest);
        state.putString("pendingDocumentExport",pendingDocumentExport);
        state.putLong("pendingGoogleRequest", pendingGoogleRequest);
        super.onSaveInstanceState(state);
    }

    /** Entra binds Android redirects to the certificate of the installed APK. */
    public String microsoftRedirectUri() {
        byte[] digest = signingCertificateDigest("SHA-1");
        if (digest == null) {
            return null;
        }
        String hash = Base64.encodeToString(digest, Base64.NO_WRAP);
        return "msauth://" + getPackageName() + "/" + Uri.encode(hash);
    }

    /**
     * Called from Rust. The digest of the certificate that signed the
     * installed APK, by an algorithm such as "SHA-256", or null.
     */
    public byte[] signingCertificateDigest(String algorithm) {
        try {
            Signature signature;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                PackageInfo info = getPackageManager().getPackageInfo(
                        getPackageName(), PackageManager.GET_SIGNING_CERTIFICATES);
                Signature[] signers = info.signingInfo.getApkContentsSigners();
                signature = signers[0];
            } else {
                @SuppressWarnings("deprecation")
                PackageInfo info = getPackageManager().getPackageInfo(
                        getPackageName(), PackageManager.GET_SIGNATURES);
                @SuppressWarnings("deprecation")
                Signature legacySignature = info.signatures[0];
                signature = legacySignature;
            }
            return MessageDigest.getInstance(algorithm).digest(signature.toByteArray());
        } catch (PackageManager.NameNotFoundException | NoSuchAlgorithmException
                 | NullPointerException | ArrayIndexOutOfBoundsException error) {
            return null;
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        if (intent.getData() != null
                && "msauth".equals(intent.getData().getScheme())
                && "com.flectar.mail".equals(intent.getData().getHost())) {
            nativeMicrosoftRedirect(intent.getData().toString());
        }
        openIntent(intent);
    }

    private static void openIntent(Intent intent) {
        if (!isFromRecentApps(intent)) {
            openNotification(intent);
            Incoming.open(intent);
        }
    }

    /**
     * Opened again from the list of recent apps, the app gets the intent that
     * once started it, and what that asked for has been opened.
     */
    static boolean isFromRecentApps(Intent intent) {
        return (intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0;
    }

    /**
     * Called from Rust. Must return quickly; Play Services completes
     * asynchronously. `accountName` names the Google account the token is
     * for; an empty one, when an account is added, lets the person pick.
     */
    public void authorizeGoogle(
            String[] requestedScopes, String accountName, long requestId, boolean interactive) {
        runOnUiThread(() -> {
            try {
                AuthorizationRequest request =
                        GoogleAuthorization.buildRequest(requestedScopes, accountName);
                Identity.getAuthorizationClient(this)
                        .authorize(request)
                        .addOnSuccessListener(
                                result -> handleAuthorization(result, requestId, interactive))
                        .addOnFailureListener(error -> deliverFailure(requestId, error));
            } catch (RuntimeException error) {
                deliverFailure(requestId, error);
            }
        });
    }

    private void handleAuthorization(
            AuthorizationResult result,
            long requestId,
            boolean interactive) {
        if (!result.hasResolution()) {
            deliverSuccess(requestId, result);
            return;
        }
        if (!interactive) {
            nativeGoogleAuthorizationResult(
                    requestId, "", 0, "needs_reauth:consent or account selection is required");
            return;
        }
        pendingGoogleRequest = requestId;
        try {
            startIntentSenderForResult(
                    result.getPendingIntent().getIntentSender(),
                    GOOGLE_AUTHORIZATION_REQUEST,
                    null,
                    0,
                    0,
                    0);
        } catch (IntentSender.SendIntentException error) {
            pendingGoogleRequest = -1;
            deliverFailure(requestId, error);
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == FILE_DOCUMENT_REQUEST) {finishDocument(resultCode,data);return;}
        if (requestCode != GOOGLE_AUTHORIZATION_REQUEST) {
            return;
        }
        long requestId = pendingGoogleRequest;
        pendingGoogleRequest = -1;
        if (requestId < 0 || data == null) {
            if (requestId >= 0) {
                nativeGoogleAuthorizationResult(requestId, "", 0, "authorization cancelled");
            }
            return;
        }
        try {
            AuthorizationResult result = Identity.getAuthorizationClient(this)
                    .getAuthorizationResultFromIntent(data);
            deliverSuccess(requestId, result);
        } catch (ApiException error) {
            deliverFailure(requestId, error);
        }
    }

    private static void deliverSuccess(long requestId, AuthorizationResult result) {
        String token = result.getAccessToken();
        if (token == null || token.isEmpty()) {
            nativeGoogleAuthorizationResult(requestId, "", 0, "no access token returned");
        } else {
            // Google access tokens are currently one hour. Rust subtracts a
            // safety window and asks AuthorizationClient for another token.
            nativeGoogleAuthorizationResult(requestId, token, 3600, "");
        }
    }

    private static void deliverFailure(long requestId, Exception error) {
        nativeGoogleAuthorizationResult(
                requestId, "", 0, GoogleAuthorization.failureText(error));
    }
}
