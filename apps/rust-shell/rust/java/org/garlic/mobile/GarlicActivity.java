package org.garlic.mobile;

import android.app.Activity;
import android.app.NativeActivity;
import android.content.Intent;
import android.net.VpnService;
import android.net.Uri;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;

public class GarlicActivity extends NativeActivity {
    private static final int REQUEST_VPN = 551, REQUEST_RESERVE = 552;
    private static final int MAX_RESERVE_BYTES = 24 * 1024;
    private int reservePick, reserveResult;
    private byte[] reserveBytes;
    private static volatile String[] pending;
    static synchronized String[] takeRequest() {
        String[] result = pending;
        pending = null;
        return result;
    }
    public void connectTunnel(String origin, String key) {
        runOnUiThread(() -> {
            if (GarlicVpn.phase != 0 && GarlicVpn.phase != -1) return;
            pending = new String[]{origin, key};
            GarlicVpn.phase = 1;
            try {
                Intent consent = VpnService.prepare(this);
                if (consent == null) launch(); else startActivityForResult(consent, REQUEST_VPN);
            } catch (RuntimeException e) { fail(); }
        });
    }
    private void fail() { takeRequest(); GarlicVpn.phase = -1; }
    private void launch() {
        try {startForegroundService(new Intent(this, GarlicVpn.class));}
        catch (RuntimeException e) {fail();}
    }
    public void pickReserveApproval(int token) {
        runOnUiThread(() -> {
            synchronized (this) {
                if (reservePick != 0) {
                    reserveResult = token;
                    reserveBytes = new byte[0];
                    return;
                }
                reservePick = token;
                reserveResult = 0;
                reserveBytes = null;
            }
            Intent request = new Intent(Intent.ACTION_OPEN_DOCUMENT);
            request.addCategory(Intent.CATEGORY_OPENABLE);
            request.setType("*/*");
            request.putExtra(Intent.EXTRA_MIME_TYPES, new String[] {
                "application/json", "application/octet-stream", "text/plain"
            });
            try {
                startActivityForResult(request, REQUEST_RESERVE);
            } catch (RuntimeException e) {
                finishReservePick(token, new byte[0]);
            }
        });
    }

    public synchronized byte[] takeReserveApproval(int token) {
        if (reserveResult != token) return null;
        byte[] bytes = reserveBytes;
        reserveResult = 0;
        reserveBytes = null;
        return bytes;
    }

    private synchronized int pendingReservePick() {
        return reservePick;
    }

    private synchronized void finishReservePick(int token, byte[] bytes) {
        if (reservePick != token) return;
        reservePick = 0;
        reserveResult = token;
        reserveBytes = bytes;
    }

    private byte[] readReserveApproval(Uri uri) {
        // Only the user-selected result URI is opened; never request
        // persistable access or read arbitrary Intent extras or paths.
        if (!"content".equals(uri.getScheme())) return new byte[0];
        try (InputStream stream = getContentResolver().openInputStream(uri);
             ByteArrayOutputStream out = new ByteArrayOutputStream()) {
            if (stream == null) return new byte[0];
            byte[] buf = new byte[2048];
            int n;
            while ((n = stream.read(buf)) > 0) {
                if (out.size() + n > MAX_RESERVE_BYTES) return new byte[0];
                out.write(buf, 0, n);
            }
            return n == -1 ? out.toByteArray() : new byte[0];
        } catch (Exception ignored) {
            return new byte[0];
        }
    }

    @Override protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request == REQUEST_VPN && GarlicVpn.phase == 1) {
            if (result == Activity.RESULT_OK) launch(); else fail();
        } else if (request == REQUEST_RESERVE) {
            final int token = pendingReservePick();
            if (token == 0) return;
            final Uri uri = result == Activity.RESULT_OK && data != null ? data.getData() : null;
            if (uri == null) {
                finishReservePick(token, new byte[0]);
            } else {
                new Thread(() -> finishReservePick(token, readReserveApproval(uri)),
                           "Garlic approval import").start();
            }
        }
    }
    private volatile long barOverlap;
    private static android.view.View surface(android.view.View view) {
        if (view instanceof android.view.SurfaceView) return view;
        if (view instanceof android.view.ViewGroup) {
            android.view.ViewGroup group=(android.view.ViewGroup)view;
            for (int i=0;i<group.getChildCount();i++) {
                android.view.View child=surface(group.getChildAt(i));
                if (child!=null) return child;
            }
        }
        return null;
    }
    private void updateBars() {
        android.view.View decor=getWindow().getDecorView(), content=surface(decor);
        android.view.WindowInsets insets=decor.getRootWindowInsets();
        if (content==null || insets==null) return;
        int[] xy=new int[2]; content.getLocationOnScreen(xy);
        android.graphics.Point display=new android.graphics.Point();
        getWindowManager().getDefaultDisplay().getRealSize(display);
        int top=insets.getStableInsetTop(),bottom=insets.getStableInsetBottom();
        if (android.os.Build.VERSION.SDK_INT>=30) {
            android.graphics.Insets bars=insets.getInsetsIgnoringVisibility(
                android.view.WindowInsets.Type.systemBars() | android.view.WindowInsets.Type.displayCutout());
            top=bars.top; bottom=bars.bottom;
        }
        barOverlap=((long)Math.max(0,top-xy[1])<<32) |
            (long)Math.max(0,xy[1]+content.getHeight()-(display.y-bottom));
    }
    @Override protected void onCreate(android.os.Bundle state) {
        super.onCreate(state);
        getWindow().getDecorView().getViewTreeObserver().addOnGlobalLayoutListener(this::updateBars);
    }
    public long overlappedBars() {return barOverlap;}
    @Override public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (focused) {
            getWindow().clearFlags(android.view.WindowManager.LayoutParams.FLAG_FULLSCREEN |
                android.view.WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS);
            if (android.os.Build.VERSION.SDK_INT >= 30) getWindow().setDecorFitsSystemWindows(true);
            getWindow().getDecorView().setSystemUiVisibility(0);
            if (android.os.Build.VERSION.SDK_INT>=30 && getWindow().getInsetsController()!=null)
                getWindow().getInsetsController().show(android.view.WindowInsets.Type.systemBars());
            getWindow().getDecorView().post(this::updateBars);
        }
    }
    public void openUpdates() {
        runOnUiThread(() -> startActivity(new Intent(Intent.ACTION_VIEW, Uri.parse("https://github.com/ifmain/Garlic/releases"))));
    }
    public int tunnelStatus() {return GarlicVpn.status();}
    public void disconnectTunnel() {
        runOnUiThread(() -> {
            takeRequest();
            if (GarlicVpn.instance != null) GarlicVpn.instance.end(); else GarlicVpn.phase = 0;
        });
    }
}
