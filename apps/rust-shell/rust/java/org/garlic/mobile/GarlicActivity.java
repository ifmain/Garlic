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
    private final java.util.concurrent.atomic.AtomicInteger backRequests = new java.util.concurrent.atomic.AtomicInteger();

    @Override public boolean dispatchKeyEvent(android.view.KeyEvent event) {
        if (event.getKeyCode() == android.view.KeyEvent.KEYCODE_BACK) {
            if (event.getAction() == android.view.KeyEvent.ACTION_UP && !event.isCanceled()) onBackPressed();
            return true;
        }
        return super.dispatchKeyEvent(event);
    }

    @Override public void onBackPressed() { backRequests.incrementAndGet(); }
    public int takeBackRequests() { return backRequests.getAndSet(0); }
    public void backgroundClient() { runOnUiThread(() -> moveTaskToBack(true)); }

    private byte[] reserveBytes;
    private String[] pending;
    private volatile int phase;
    private volatile int updateProxyPort;
    private volatile String actualOrigin = "";
    private android.os.Messenger service;
    private boolean bound, starting;
    private final android.os.Handler handler = new android.os.Handler(android.os.Looper.getMainLooper());
    private final android.os.Messenger replies = new android.os.Messenger(new android.os.Handler(android.os.Looper.getMainLooper(), msg -> {
        if (msg.arg1 != 0 || !starting) {
            phase = msg.arg1;
            updateProxyPort = msg.getData().getInt("updateProxyPort");
            starting = false;
            String value = msg.getData().getString("route");
            if (value != null) actualOrigin = value;
        }
        return true;
    }));
    private void command(int what) {
        if (service == null) return;
        android.os.Message msg = android.os.Message.obtain(null, what);
        msg.replyTo = replies;
        try { service.send(msg); } catch (android.os.RemoteException ignored) { phase = -1; starting = false; }
    }
    private final Runnable poll = new Runnable() {
        public void run() { command(GarlicVpn.QUERY); handler.postDelayed(this, 500); }
    };
    private final android.content.ServiceConnection connection = new android.content.ServiceConnection() {
        public void onServiceConnected(android.content.ComponentName name, android.os.IBinder binder) {
            service = new android.os.Messenger(binder);
            command(GarlicVpn.QUERY);
        }
        public void onServiceDisconnected(android.content.ComponentName name) { service = null; phase = -1; updateProxyPort = 0; starting = false; }
    };
    private final Runnable updateTick = new Runnable() {
        public void run() { GarlicUpdate.automatic(GarlicActivity.this); handler.postDelayed(this, 60000); }
    };
    @Override protected void onStart() {
        super.onStart();
        bound = bindService(new Intent(this, GarlicVpn.class).setAction(GarlicVpn.CONTROL), connection, BIND_AUTO_CREATE);
        handler.post(poll); handler.postDelayed(updateTick, 1200);
    }
    @Override protected void onStop() {
        GarlicUpdate.stopped();
        handler.removeCallbacks(updateTick); handler.removeCallbacks(poll);
        if (bound) { unbindService(connection); bound = false; service = null; }
        super.onStop();
    }
    public String connectedOrigin() { return actualOrigin; }
    int updateProxyPort() { return phase == 3 ? updateProxyPort : 0; }
    public void connectTunnel(String origin, String key, String mode) {
        runOnUiThread(() -> {
            if (phase != 0 && phase != -1 && phase != -3) return;
            String protocol = mode.startsWith("takeover-") ? mode.substring(9) : mode;
            actualOrigin = protocol.equals("dev") ? "Dev Connection · резерв HTTPS" : (protocol.startsWith("trust") ? "TrustTunnel" : "Garlic") + " · " + (protocol.endsWith("-ru") ? "T1/T2" : origin);
            pending = new String[]{origin, key, mode};
            phase = 1; starting = true;
            try {
                Intent consent = VpnService.prepare(this);
                if (consent == null) launch(); else startActivityForResult(consent, REQUEST_VPN);
            } catch (RuntimeException e) { fail(); }
        });
    }
    private void fail() { pending = null; starting = false; phase = -1; }
    private void launch() {
        try {startForegroundService(new Intent(this, GarlicVpn.class).putExtra("request", pending).putExtra("route", actualOrigin)); pending = null;}
        catch (RuntimeException e) {fail(); return;}
        if (android.os.Build.VERSION.SDK_INT >= 33 &&
                checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != android.content.pm.PackageManager.PERMISSION_GRANTED &&
                !getPreferences(MODE_PRIVATE).getBoolean("askedTunnelNotifications", false)) {
            getPreferences(MODE_PRIVATE).edit().putBoolean("askedTunnelNotifications", true).apply();
            requestPermissions(new String[]{android.Manifest.permission.POST_NOTIFICATIONS}, 553);
        }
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

    public boolean clearVpnJournal() {
        try {
            VpnJournal.clear(this);
            return true;
        } catch (java.io.IOException error) {
            return false;
        }
    }

    public void shareVpnJournal() {
        new Thread(() -> {
            try {
                java.io.File file = VpnJournal.snapshot(this);
                Uri uri = UpdateProvider.journalUri(this, file.getName());
                Intent share = new Intent(Intent.ACTION_SEND).setType("text/plain")
                    .putExtra(Intent.EXTRA_STREAM, uri).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
                share.setClipData(android.content.ClipData.newRawUri("Garlic journal", uri));
                runOnUiThread(() -> startActivity(Intent.createChooser(share, "Отправить журнал Garlic")));
            } catch (java.io.IOException error) {
                scanMessage("Не удалось подготовить файл журнала.");
            }
        }, "Garlic journal export").start();
    }

    private static final int REQUEST_PAIR_CAMERA = 8220, REQUEST_PAIR_PHOTO = 8221;
    private final java.util.concurrent.atomic.AtomicReference<String> pairingScan =
        new java.util.concurrent.atomic.AtomicReference<>();

    public void scanPairingCode() {
        runOnUiThread(() -> new android.app.AlertDialog.Builder(this)
            .setTitle("Сканировать QR-код")
            .setItems(new String[]{"Камера", "Выбрать фото"}, (dialog, option) -> {
                Intent intent = option == 0
                    ? new Intent(this, PairingScanner.class)
                    : new Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("image/*");
                try {
                    startActivityForResult(intent, option == 0 ? REQUEST_PAIR_CAMERA : REQUEST_PAIR_PHOTO);
                } catch (android.content.ActivityNotFoundException error) {
                    scanMessage("Не удалось выбрать изображение с QR-кодом.");
                }
            }).show());
    }

    public String takePairingScan() {
        return pairingScan.getAndSet(null);
    }

    public String clipboardText() {
        android.content.ClipboardManager clipboard = getSystemService(android.content.ClipboardManager.class);
        android.content.ClipData clip = clipboard == null ? null : clipboard.getPrimaryClip();
        if (clip == null || clip.getItemCount() == 0) return null;
        CharSequence value = clip.getItemAt(0).getText();
        return value != null && value.length() <= 4096 ? value.toString() : null;
    }

    private void scanMessage(String message) {
        runOnUiThread(() -> android.widget.Toast.makeText(this, message, android.widget.Toast.LENGTH_LONG).show());
    }

    private android.graphics.Bitmap pairingPhoto(Uri uri) throws java.io.IOException {
        if (uri == null || !"content".equals(uri.getScheme())) return null;
        android.graphics.BitmapFactory.Options options = new android.graphics.BitmapFactory.Options();
        options.inJustDecodeBounds = true;
        try (InputStream input = getContentResolver().openInputStream(uri)) {
            android.graphics.BitmapFactory.decodeStream(input, null, options);
        }
        options.inSampleSize = 1;
        int dimension = Math.max(options.outWidth, options.outHeight);
        while (dimension / options.inSampleSize > 1800) options.inSampleSize *= 2;
        options.inJustDecodeBounds = false;
        try (InputStream input = getContentResolver().openInputStream(uri)) {
            return android.graphics.BitmapFactory.decodeStream(input, null, options);
        }
    }

    private void decodePairingPhoto(Uri uri) {
        try {
            android.graphics.Bitmap image = pairingPhoto(uri);
            if (image == null || image.getWidth() > 2000 || image.getHeight() > 2000)
                throw new IllegalArgumentException();
            int width = image.getWidth(), height = image.getHeight();
            int[] pixels = new int[width * height];
            image.getPixels(pixels, 0, width, 0, 0, width, height);
            com.google.zxing.BinaryBitmap bitmap = new com.google.zxing.BinaryBitmap(
                new com.google.zxing.common.HybridBinarizer(new com.google.zxing.RGBLuminanceSource(width, height, pixels)));
            String code = PairingScanner.decode(bitmap);
            if (code == null)
                throw new IllegalArgumentException();
            pairingScan.set(code);
        } catch (Exception error) {
            scanMessage("QR-код привязки не распознан. Поместите весь код в кадр или выберите снимок экрана.");
        }
    }

    @Override protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request == REQUEST_PAIR_CAMERA) {
            if (result == Activity.RESULT_OK && data != null) pairingScan.set(data.getStringExtra(PairingScanner.CODE));
            return;
        }
        if (request == REQUEST_PAIR_PHOTO) {
            if (result == Activity.RESULT_OK && data != null)
                new Thread(() -> decodePairingPhoto(data.getData()), "Garlic QR decoder").start();
            return;
        }
        if (request == 8217) {
            if (getPackageManager().canRequestPackageInstalls()) GarlicUpdate.install(this);
            else android.widget.Toast.makeText(this, "Android не разрешил установку обновления.", android.widget.Toast.LENGTH_LONG).show();
            return;
        }
        if (request == REQUEST_VPN && phase == 1) {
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
    private volatile String installedVersion = "";

    private int barDimension(String name) {
        int resource=getResources().getIdentifier(name,"dimen","android");
        return resource==0 ? 0 : getResources().getDimensionPixelSize(resource);
    }
    private void updateBars() {
        android.view.View decor=getWindow().getDecorView();
        android.view.WindowInsets insets=decor.getRootWindowInsets();
        int top=barDimension("status_bar_height"),bottom=barDimension("navigation_bar_height");
        if (insets!=null) {
            top=Math.max(top,insets.getStableInsetTop());
            bottom=Math.max(bottom,insets.getStableInsetBottom());
            if (android.os.Build.VERSION.SDK_INT>=30) {
                android.graphics.Insets bars=insets.getInsetsIgnoringVisibility(
                    android.view.WindowInsets.Type.systemBars() | android.view.WindowInsets.Type.displayCutout());
                top=Math.max(top,bars.top); bottom=Math.max(bottom,bars.bottom);
            }
        }
        // NativeActivity renders into its native window independently of the Java content view.
        barOverlap=((long)top<<32) | (long)bottom;
    }
    @Override protected void onCreate(android.os.Bundle state) {
        super.onCreate(state);
        try { installedVersion = getPackageManager().getPackageInfo(getPackageName(), 0).versionName; }
        catch (android.content.pm.PackageManager.NameNotFoundException ignored) {}
        getWindow().getDecorView().getViewTreeObserver().addOnGlobalLayoutListener(this::updateBars);
    }
    public long overlappedBars() {return barOverlap;}
    private boolean darkBars;
    public void setDarkThemeBars(boolean dark) {
        runOnUiThread(() -> { darkBars = dark; applyBarTheme(); });
    }
    private void applyBarTheme() {
        int flags = darkBars ? 0 : android.view.View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR |
            android.view.View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
        getWindow().getDecorView().setSystemUiVisibility(flags);
        getWindow().setStatusBarColor(darkBars ? 0xff171717 : 0xffffffff);
        getWindow().setNavigationBarColor(darkBars ? 0xff1c1c1c : 0xfff7f7f7);
    }
    @Override public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (focused) {
            getWindow().clearFlags(android.view.WindowManager.LayoutParams.FLAG_FULLSCREEN |
                android.view.WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS);
            if (android.os.Build.VERSION.SDK_INT >= 30) getWindow().setDecorFitsSystemWindows(true);
            applyBarTheme();
            if (android.os.Build.VERSION.SDK_INT>=30 && getWindow().getInsetsController()!=null)
                getWindow().getInsetsController().show(android.view.WindowInsets.Type.systemBars());
            getWindow().getDecorView().post(this::updateBars);
        }
    }
    public boolean includePrereleases() {
        return getSharedPreferences("updates", MODE_PRIVATE).getBoolean("includePrereleases", true);
    }
    public void setIncludePrereleases(boolean enabled) {
        getSharedPreferences("updates", MODE_PRIVATE).edit().putBoolean("includePrereleases", enabled).apply();
        runOnUiThread(() -> GarlicUpdate.automatic(this));
    }
    public void openUpdates() {
        runOnUiThread(() -> GarlicUpdate.start(this, includePrereleases()));
    }
    String installedVersion() { return installedVersion; }
    public String updateBanner() { return GarlicUpdate.banner(this); }
    public int tunnelStatus() {return phase;}
    public void acknowledgeAuthorization() {
        runOnUiThread(() -> command(GarlicVpn.ACKNOWLEDGE_AUTHORIZATION));
    }
    public void disconnectTunnel() {
        runOnUiThread(() -> {
            pending = null; starting = false; command(GarlicVpn.STOP);
        });
    }
}
