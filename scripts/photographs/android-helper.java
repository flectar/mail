// Locks a password as the app does on Android (platform/android/src/credentials.rs)
// and prints the file it keeps them in. android.py starts it as root, and it becomes
// the app's own user, whose key it makes: the app then finds a key of its own.
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;

import java.nio.charset.StandardCharsets;
import java.security.Key;
import java.security.KeyStore;
import java.util.Base64;
import java.util.StringJoiner;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;

public final class Helper {
    private static final String ALIAS = "com.flectar.mail.credentials.v1";

    // The app's user, the password, and how many accounts have it.
    public static void main(String[] given) throws Exception {
        // As the app's user Android's runtime doesn't start here, so it is changed now.
        for (String change : new String[] {"setgid", "setuid"}) {
            Class.forName("android.system.Os").getMethod(change, int.class).invoke(null, Integer.parseInt(given[0]));
        }
        // Android does this for an app before the app starts.
        Class.forName("android.security.keystore2.AndroidKeyStoreProvider").getMethod("install").invoke(null);
        KeyGenerator maker = KeyGenerator.getInstance("AES", "AndroidKeyStore");
        maker.init(new KeyGenParameterSpec.Builder(
                        ALIAS, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        maker.generateKey();
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        Key key = store.getKey(ALIAS, null);
        Base64.Encoder words = Base64.getUrlEncoder().withoutPadding();
        StringJoiner entries = new StringJoiner(",", "{", "}");
        for (int account = 1; account <= Integer.parseInt(given[2]); account++) {
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.ENCRYPT_MODE, key);
            byte[] locked = cipher.doFinal(given[1].getBytes(StandardCharsets.UTF_8));
            entries.add("\"" + account + ":password\":\"v1." + words.encodeToString(cipher.getIV())
                    + "." + words.encodeToString(locked) + "\"");
        }
        System.out.println(entries);
        System.exit(0);
    }
}
