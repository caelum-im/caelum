// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Log;

import java.nio.ByteBuffer;
import java.security.KeyStore;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Seals Caelum's secrets file with an AES-256-GCM key kept in the Android
 * Keystore. The key never leaves the Keystore, so a copy of the app's files
 * alone cannot be decrypted. Called from Rust over JNI.
 *
 * Sealed format: a 12-byte IV, then the ciphertext with its 16-byte tag.
 */
public final class SecretBox {
    private static final String TAG = BuildConfig.FLAVOR;
    private static final String KEYSTORE = "AndroidKeyStore";
    private static final String ALIAS = BuildConfig.FLAVOR + "-secrets";
    private static final String TRANSFORMATION = "AES/GCM/NoPadding";
    private static final int IV_BYTES = 12;
    private static final int TAG_BITS = 128;

    private SecretBox() {}

    /** The sealed bytes, or null if the Keystore failed. */
    public static synchronized byte[] seal(byte[] plain) {
        try {
            Cipher cipher = Cipher.getInstance(TRANSFORMATION);
            // The Keystore picks the IV; it does not accept one from the caller.
            cipher.init(Cipher.ENCRYPT_MODE, key(true));
            byte[] iv = cipher.getIV();
            byte[] body = cipher.doFinal(plain);
            return ByteBuffer.allocate(iv.length + body.length).put(iv).put(body).array();
        } catch (Exception e) {
            Log.e(TAG, "cannot seal secrets", e);
            return null;
        }
    }

    /** The opened bytes, or null if the key is missing or the data was altered. */
    public static synchronized byte[] open(byte[] sealed) {
        try {
            if (sealed.length < IV_BYTES) return null;
            SecretKey key = key(false);
            if (key == null) {
                Log.e(TAG, "no Keystore key for the secrets file");
                return null;
            }
            Cipher cipher = Cipher.getInstance(TRANSFORMATION);
            cipher.init(Cipher.DECRYPT_MODE, key,
                    new GCMParameterSpec(TAG_BITS, sealed, 0, IV_BYTES));
            return cipher.doFinal(sealed, IV_BYTES, sealed.length - IV_BYTES);
        } catch (Exception e) {
            Log.e(TAG, "cannot open secrets", e);
            return null;
        }
    }

    private static SecretKey key(boolean create) throws Exception {
        KeyStore store = KeyStore.getInstance(KEYSTORE);
        store.load(null);
        if (store.getKey(ALIAS, null) instanceof SecretKey existing) return existing;
        if (!create) return null;
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE);
        generator.init(new KeyGenParameterSpec.Builder(ALIAS,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build());
        return generator.generateKey();
    }
}
