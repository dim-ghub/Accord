package dev.accord;

import android.content.ComponentName;
import android.content.Context;
import android.net.Uri;
import android.os.Bundle;
import android.telecom.CallAudioState;
import android.telecom.Connection;
import android.telecom.ConnectionRequest;
import android.telecom.ConnectionService;
import android.telecom.DisconnectCause;
import android.telecom.PhoneAccount;
import android.telecom.PhoneAccountHandle;
import android.telecom.TelecomManager;
import android.util.Log;

import java.util.HashMap;

/**
 * Self-managed Android Telecom ConnectionService for Accord calls.
 *
 * Registers Accord as a VoIP calling app with Android Telecom so ongoing calls integrate
 * with system call state, Bluetooth headset / car audio routing, and hardware call controls.
 */
public class AccordConnectionService extends ConnectionService {
    private static final String TAG = "AccordTelecom";
    private static final String ACCOUNT_ID = "accord_voip";
    private static final String EXTRA_SESSION_ID = "dev.accord.EXTRA_SESSION_ID";
    private static final String EXTRA_CALL_TITLE = "dev.accord.EXTRA_CALL_TITLE";

    private static final HashMap<Long, AccordConnection> sActive = new HashMap<>();

    private static PhoneAccountHandle accountHandle(Context ctx) {
        return new PhoneAccountHandle(new ComponentName(ctx, AccordConnectionService.class), ACCOUNT_ID);
    }

    /** Idempotently register Accord's self-managed PhoneAccount with TelecomManager. */
    public static void registerAccount(Context ctx) {
        TelecomManager tm = ctx.getSystemService(TelecomManager.class);
        if (tm == null) return;
        try {
            PhoneAccountHandle handle = accountHandle(ctx);
            PhoneAccount account = PhoneAccount.builder(handle, "Accord")
                    .setCapabilities(PhoneAccount.CAPABILITY_SELF_MANAGED)
                    .build();
            tm.registerPhoneAccount(account);
        } catch (Exception e) {
            Log.w(TAG, "registerPhoneAccount failed: " + e);
        }
    }

    /** Register an active outgoing/joined VoIP call with Android Telecom. */
    public static void startCall(Context ctx, long sessionId, String title) {
        TelecomManager tm = ctx.getSystemService(TelecomManager.class);
        if (tm == null) return;
        registerAccount(ctx);
        try {
            String label = (title != null && !title.isEmpty()) ? title : "Accord Call";
            Bundle callExtras = new Bundle();
            callExtras.putLong(EXTRA_SESSION_ID, sessionId);
            callExtras.putString(EXTRA_CALL_TITLE, label);

            Bundle extras = new Bundle();
            extras.putParcelable(TelecomManager.EXTRA_PHONE_ACCOUNT_HANDLE, accountHandle(ctx));
            extras.putParcelable(TelecomManager.EXTRA_OUTGOING_CALL_EXTRAS, callExtras);

            Uri address = Uri.fromParts("sip", Uri.encode(label) + "@accord", null);
            tm.placeCall(address, extras);
        } catch (SecurityException e) {
            // Device without Telecom or permission denied: CallService still keeps the mic alive.
            Log.w(TAG, "placeCall unavailable: " + e);
        } catch (Exception e) {
            Log.w(TAG, "placeCall failed: " + e);
        }
    }

    /** Disconnect and clean up the Telecom connection when the call ends in-app. */
    public static void endCall(long sessionId) {
        AccordConnection conn;
        synchronized (sActive) {
            conn = sActive.remove(sessionId);
        }
        if (conn != null) {
            conn.finishLocal();
        }
    }

    /** Switch the Telecom audio route (e.g. earpiece, speaker, Bluetooth, wired headset). */
    public static void setAudioRoute(long sessionId, int route) {
        AccordConnection conn;
        synchronized (sActive) {
            conn = sActive.get(sessionId);
        }
        if (conn != null) {
            conn.setAudioRoute(route);
        }
    }

    @Override
    public Connection onCreateOutgoingConnection(PhoneAccountHandle handle, ConnectionRequest request) {
        Bundle extras = request != null ? request.getExtras() : null;
        long sessionId = extras != null ? extras.getLong(EXTRA_SESSION_ID, 0L) : 0L;
        String title = extras != null ? extras.getString(EXTRA_CALL_TITLE, "Accord Call") : "Accord Call";

        AccordConnection conn = new AccordConnection(sessionId);
        conn.setConnectionProperties(Connection.PROPERTY_SELF_MANAGED);
        conn.setAudioModeIsVoip(true);
        conn.setCallerDisplayName(title, TelecomManager.PRESENTATION_ALLOWED);
        conn.setConnectionCapabilities(
                Connection.CAPABILITY_MUTE
                        | Connection.CAPABILITY_HOLD
                        | Connection.CAPABILITY_SUPPORT_HOLD);
        if (request != null && request.getAddress() != null) {
            conn.setAddress(request.getAddress(), TelecomManager.PRESENTATION_ALLOWED);
        }
        conn.setActive();

        if (sessionId != 0L) {
            synchronized (sActive) {
                sActive.put(sessionId, conn);
            }
        }
        return conn;
    }

    @Override
    public void onCreateOutgoingConnectionFailed(PhoneAccountHandle handle, ConnectionRequest request) {
        Log.w(TAG, "Outgoing Telecom connection rejected by system");
    }

    private static final class AccordConnection extends Connection {
        private final long mSessionId;
        private boolean mFinished;

        AccordConnection(long sessionId) {
            mSessionId = sessionId;
        }

        void finishLocal() {
            if (mFinished) return;
            mFinished = true;
            setDisconnected(new DisconnectCause(DisconnectCause.LOCAL));
            destroy();
        }

        private void finishFromSystem(int cause) {
            if (mFinished) return;
            mFinished = true;
            synchronized (sActive) {
                sActive.remove(mSessionId);
            }
            setDisconnected(new DisconnectCause(cause));
            destroy();
            if (mSessionId != 0L) {
                CallActivity.closeSession(mSessionId);
            }
        }

        @Override
        public void onDisconnect() {
            finishFromSystem(DisconnectCause.LOCAL);
        }

        @Override
        public void onAbort() {
            finishFromSystem(DisconnectCause.CANCELED);
        }

        @Override
        public void onHold() {
            setOnHold();
        }

        @Override
        public void onUnhold() {
            setActive();
        }

        @Override
        public void onCallAudioStateChanged(CallAudioState state) {
            if (state != null) {
                Log.d(TAG, "Call audio route changed: route=" + state.getRoute() + " muted=" + state.isMuted());
            }
        }
    }
}
