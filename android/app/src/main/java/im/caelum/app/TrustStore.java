// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.util.Log;

import java.security.KeyStore;
import java.security.cert.Certificate;
import java.util.ArrayList;
import java.util.Enumeration;
import java.util.List;

/**
 * The certificate authorities Android trusts, for the Rust side's TLS: the
 * system's, as Android updates them and without those the user turned off,
 * and those the user installed, so that servers with a private authority
 * work once its certificate is installed in the settings. Which of their
 * certificates were revoked, the Rust side finds out itself.
 * Called from Rust on any thread.
 */
public final class TrustStore {
    private TrustStore() {}

    /** The authorities' certificates, DER-encoded; none if unreadable. */
    public static byte[][] certificates() {
        List<byte[]> certificates = new ArrayList<>();
        try {
            KeyStore store = KeyStore.getInstance("AndroidCAStore");
            store.load(null, null);
            for (Enumeration<String> aliases = store.aliases(); aliases.hasMoreElements(); ) {
                Certificate certificate = store.getCertificate(aliases.nextElement());
                if (certificate != null) {
                    certificates.add(certificate.getEncoded());
                }
            }
        } catch (Exception e) {
            Log.e(BuildConfig.FLAVOR, "cannot read the trusted certificates", e);
        }
        return certificates.toArray(new byte[0][]);
    }
}
