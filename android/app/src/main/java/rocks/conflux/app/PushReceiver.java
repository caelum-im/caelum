// SPDX-License-Identifier: GPL-3.0-or-later
package rocks.conflux.app;

import android.util.Log;

import org.unifiedpush.android.connector.FailedReason;
import org.unifiedpush.android.connector.PushService;
import org.unifiedpush.android.connector.data.PushEndpoint;
import org.unifiedpush.android.connector.data.PushMessage;

/**
 * What the UnifiedPush distributor sends: endpoints for the accounts, and
 * pushes. A push while the app is open needs nothing, as the app is
 * connected; otherwise it wakes the app in the background.
 */
public class PushReceiver extends PushService {
    @Override public void onNewEndpoint(PushEndpoint endpoint, String account) {
        Push.endpoint(account, endpoint.getUrl());
    }

    @Override public void onMessage(PushMessage message, String account) {
        if (ConfluxActivity.current() != null) return;
        ConnectionService.wake(this, account, message.getContent());
    }

    @Override public void onRegistrationFailed(FailedReason reason, String account) {
        Log.w("conflux", "UnifiedPush registration failed: " + reason);
        Push.endpoint(account, null);
    }

    @Override public void onUnregistered(String account) {
        Push.endpoint(account, null);
    }
}
