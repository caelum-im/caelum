// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.util.Log;

import org.json.JSONException;
import org.json.JSONObject;
import org.unifiedpush.android.connector.FailedReason;
import org.unifiedpush.android.connector.PushService;
import org.unifiedpush.android.connector.data.PushEndpoint;
import org.unifiedpush.android.connector.data.PushMessage;

import java.nio.charset.StandardCharsets;

/**
 * What the UnifiedPush distributor sends: endpoints for the accounts, and
 * pushes. A push while the app is open needs nothing, as the app is
 * connected; otherwise it wakes the app in the background.
 */
public class PushReceiver extends PushService {
    @Override public void onNewEndpoint(PushEndpoint endpoint, String account) {
        Push.endpoint(this, account, endpoint);
    }

    @Override public void onMessage(PushMessage message, String account) {
        byte[] content = message.getContent();
        JSONObject matrix = matrixNotification(content);
        if (matrix != null) {
            // The Matrix server also pushes when the unread count changes,
            // as when the user reads elsewhere: then there is no event to
            // fetch, and at 0 nothing left to notify about. Above 0, the
            // account wakes to learn which rooms were read, if it shows
            // notifications that may be for them.
            JSONObject counts = matrix.optJSONObject("counts");
            if (counts != null && counts.optInt("unread", -1) == 0) {
                Notifications.dismissAccount(this, account);
            }
            if (matrix.optString("event_id").isEmpty()
                    && (counts == null || counts.optInt("unread", 0) == 0
                        || !Notifications.showsAccount(this, account))) {
                return;
            }
        }
        if (MainActivity.current() != null) return;
        ConnectionService.wake(this, account, content);
    }

    /** The notification a Matrix push carries, or null for other pushes. */
    private static JSONObject matrixNotification(byte[] content) {
        try {
            return new JSONObject(new String(content, StandardCharsets.UTF_8))
                    .optJSONObject("notification");
        } catch (JSONException e) {
            return null;
        }
    }

    @Override public void onRegistrationFailed(FailedReason reason, String account) {
        Log.w(BuildConfig.FLAVOR, "UnifiedPush registration failed: " + reason);
        Push.gone(this, account);
    }

    @Override public void onUnregistered(String account) {
        Push.gone(this, account);
    }
}
