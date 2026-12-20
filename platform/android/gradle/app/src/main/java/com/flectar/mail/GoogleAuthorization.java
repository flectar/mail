package com.flectar.mail;

import android.accounts.Account;
import android.content.Context;
import android.os.Handler;
import android.os.Looper;

import com.google.android.gms.auth.api.identity.AuthorizationRequest;
import com.google.android.gms.auth.api.identity.AuthorizationResult;
import com.google.android.gms.auth.api.identity.Identity;
import com.google.android.gms.common.api.ApiException;
import com.google.android.gms.common.api.CommonStatusCodes;
import com.google.android.gms.common.api.Scope;

import java.util.ArrayList;
import java.util.List;

/**
 * Google authorization without the activity, as a check for new mail in the
 * background needs: a token comes back only when no consent or account choice
 * is needed, since nobody can be asked. Signing in stays with the activity.
 */
final class GoogleAuthorization {
    private GoogleAuthorization() {}

    private static native void nativeResult(
            long requestId,
            String accessToken,
            long expiresInSeconds,
            String error);

    /** The Google account type on Android. */
    private static final String GOOGLE_ACCOUNT_TYPE = "com.google";

    /**
     * A request for `requestedScopes` for the Google account named
     * `accountName`, and for no other. With no name, the person picks the
     * account: otherwise Play services answers for the account it already
     * authorized this app with, and a second account could never be added.
     */
    static AuthorizationRequest buildRequest(String[] requestedScopes, String accountName) {
        List<Scope> scopes = new ArrayList<>(requestedScopes.length);
        for (String scope : requestedScopes) {
            scopes.add(new Scope(scope));
        }
        AuthorizationRequest.Builder builder = AuthorizationRequest.builder()
                .setRequestedScopes(scopes);
        if (accountName != null && !accountName.isEmpty()) {
            builder.setAccount(new Account(accountName, GOOGLE_ACCOUNT_TYPE));
        } else {
            builder.setPrompt(AuthorizationRequest.Prompt.SELECT_ACCOUNT);
        }
        return builder.build();
    }

    /** Called from Rust. Returns at once; Play Services answers later. */
    static void authorize(
            Context context, String[] requestedScopes, String accountName, long requestId) {
        new Handler(Looper.getMainLooper()).post(() -> {
            try {
                AuthorizationRequest request = buildRequest(requestedScopes, accountName);
                Identity.getAuthorizationClient(context)
                        .authorize(request)
                        .addOnSuccessListener(result -> deliver(requestId, result))
                        .addOnFailureListener(error -> fail(requestId, error));
            } catch (RuntimeException error) {
                fail(requestId, error);
            }
        });
    }

    private static void deliver(long requestId, AuthorizationResult result) {
        if (result.hasResolution()) {
            nativeResult(requestId, "", 0, "needs_reauth:consent or account selection is required");
            return;
        }
        String token = result.getAccessToken();
        if (token == null || token.isEmpty()) {
            nativeResult(requestId, "", 0, "no access token returned");
        } else {
            // As for the activity's tokens: one hour, which Rust shortens by
            // a safety window.
            nativeResult(requestId, token, 3600, "");
        }
    }

    private static void fail(long requestId, Exception error) {
        nativeResult(requestId, "", 0, failureText(error));
    }

    /** Marks a failure as being about the account a request named. */
    static final String ACCOUNT_UNAVAILABLE = "account_unavailable:";

    /**
     * What Rust is told of a failed authorization. INVALID_ACCOUNT, for an
     * account name Play services can't use, and SIGN_IN_REQUIRED, for an
     * account that isn't signed in, are both about the named account, which
     * Rust answers by letting the person pick the account.
     */
    static String failureText(Exception error) {
        String detail = error.getMessage();
        if (detail == null || detail.isEmpty()) {
            detail = error.getClass().getSimpleName();
        }
        if (error instanceof ApiException) {
            int status = ((ApiException) error).getStatusCode();
            if (status == CommonStatusCodes.INVALID_ACCOUNT
                    || status == CommonStatusCodes.SIGN_IN_REQUIRED) {
                return ACCOUNT_UNAVAILABLE + detail;
            }
        }
        return detail;
    }
}
