package com.flectar.mail;

import android.content.Context;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;

/**
 * Tells the app of the network it uses, while it is in front: another one, or
 * none, or whether it is metered. The accounts then look for mail
 * (flectar_mail_core::connectivity), and downloads wait on mobile data.
 */
final class NetworkWatch extends ConnectivityManager.NetworkCallback {
    /** The one registered now. */
    private static NetworkWatch registered;

    // What was told last. Android repeats a network's capabilities whenever
    // any changes, such as the strength of the signal.
    private static boolean told;
    private static boolean available;
    private static boolean metered;
    private static long network;

    private NetworkWatch() { }

    /**
     * Called from Rust when the app comes to the front and leaves it. Whether
     * Android calls back from now on, or no longer does.
     */
    static synchronized boolean follow(Context context, boolean inFront) {
        if (inFront == (registered != null)) {
            return true;
        }
        ConnectivityManager manager = context.getApplicationContext()
                .getSystemService(ConnectivityManager.class);
        if (manager == null) {
            return false;
        }
        if (inFront) {
            // Android answers right away with the network in use, which the
            // app hears of even if nothing changed: it may be another window,
            // or have asked for itself meanwhile.
            told = false;
            NetworkWatch watch = new NetworkWatch();
            manager.registerDefaultNetworkCallback(watch);
            registered = watch;
        } else {
            NetworkWatch watch = registered;
            registered = null;
            manager.unregisterNetworkCallback(watch);
        }
        return true;
    }

    // Follows onAvailable at once from Android 8 on.
    @Override
    public void onCapabilitiesChanged(Network now, NetworkCapabilities capabilities) {
        tell(this, true,
                !capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED),
                now.getNetworkHandle());
    }

    @Override
    public void onLost(Network lost) {
        tell(this, false, false, 0);
    }

    private static synchronized void tell(NetworkWatch from, boolean nowAvailable,
            boolean nowMetered, long nowNetwork) {
        // One that was on its way as the app left the front.
        if (from != registered) {
            return;
        }
        if (told && available == nowAvailable && metered == nowMetered
                && network == nowNetwork) {
            return;
        }
        told = true;
        available = nowAvailable;
        metered = nowMetered;
        network = nowNetwork;
        nativeChanged(nowAvailable, nowMetered, nowNetwork);
    }

    private static native void nativeChanged(boolean available, boolean metered, long network);
}
