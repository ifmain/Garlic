package org.garlic.mobile;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.content.Intent;
import android.net.VpnService;
import android.os.ParcelFileDescriptor;
import java.util.UUID;

public class GarlicVpn extends VpnService {
    static { System.loadLibrary("garlic_demo"); }
    static final String CONTROL = "org.garlic.mobile.VPN_CONTROL";
    static final int QUERY = 1, STOP = 2, ACKNOWLEDGE_AUTHORIZATION = 3;
    private static final int AUTHORIZATION_REQUIRED = -2;
    private static final int DEVICE_IN_USE = -3;
    private static final int DEVICE_LIMIT = -4;
    private static final int CONFIGURATION_ERROR = -5;
    private static final int RECONNECTING = 5;
    private Thread worker;
    private volatile String route = "";
    private final android.os.Messenger control = new android.os.Messenger(new android.os.Handler(android.os.Looper.getMainLooper(), message -> {
        if (message.what == STOP && worker != null) end();
        if (message.what == ACKNOWLEDGE_AUTHORIZATION && phase == AUTHORIZATION_REQUIRED && worker == null) phase = 0;
        if (message.replyTo != null) {
            android.os.Message reply = android.os.Message.obtain(null, QUERY, status(), 0);
            reply.getData().putString("route", route);
            reply.getData().putInt("updateProxyPort", updateProxyPort());
            try { message.replyTo.send(reply); } catch (android.os.RemoteException ignored) { }
        }
        return true;
    }));
    @Override public android.os.IBinder onBind(Intent intent) {
        return CONTROL.equals(intent.getAction()) ? control.getBinder() : super.onBind(intent);
    }
    static volatile int phase;
    private static native void reset();
    private static native void halt();
    private static native boolean ready();
    private static native int updateProxyPort();
    private native int runTunnel(int fd, String origin, String key, String device, String directory, String mode, int attempt);
    private volatile boolean stopping;
    private final Object retrySignal = new Object();
    private volatile long readyAt;
    static int status() {
        int current = phase;
        return (current == 2 || current == RECONNECTING) && ready() ? 3 : current;
    }
    private static native long trafficBytes(boolean download);
    private static native String protocol();
    private final android.os.Handler ticker = new android.os.Handler(android.os.Looper.getMainLooper());
    private String selected = "", previousText = "";
    private long lastTime, lastDown, lastUp;
    private long reportAt, reportDown, reportUp, reportedStart = -1;
    private volatile long startedAt;
    private static String rate(long count, long elapsed) {
        double perSecond = 1000.0 * count / elapsed;
        if (perSecond < 1024) return Math.round(perSecond) + " Б/с";
        if (perSecond < 1048576) return String.format(java.util.Locale.getDefault(), "%.1f КиБ/с", perSecond / 1024);
        return String.format(java.util.Locale.getDefault(), "%.1f МиБ/с", perSecond / 1048576);
    }
    private Notification notification(String title, String detail) {
        return new Notification.Builder(this,"tunnel")
            .setSmallIcon(getResources().getIdentifier("ic_garlic_notification","drawable",getPackageName()))
            .setContentTitle(title).setContentText(detail).setShowWhen(false)
            .setContentIntent(android.app.PendingIntent.getActivity(this, 0,
                new Intent(this, GarlicActivity.class).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
                android.app.PendingIntent.FLAG_IMMUTABLE))
            .setOnlyAlertOnce(true).setOngoing(true).build();
    }
    private final Runnable sample = new Runnable() {
        public void run() {
            if (worker == null) return;
            long now = android.os.SystemClock.elapsedRealtime();
            long elapsed = Math.max(1, now - lastTime), down = trafficBytes(true), up = trafficBytes(false);
            String current = protocol();
            String title = current == null || current.isEmpty() ? selected : current;
            String detail = status() == 3 ? "↓ " + rate(down - lastDown, elapsed) + "   ↑ " + rate(up - lastUp, elapsed)
                : (stopping ? "Отключение…" : phase == RECONNECTING ? "Переподключение…" : "Подключение…");
            if (!(title + detail).equals(previousText)) {
                getSystemService(NotificationManager.class).notify(17, notification(title, detail));
                previousText = title + detail;
            }
            if (status() == 3 && reportedStart != startedAt) {
                reportedStart = startedAt;
                readyAt = now;
                event(title + " готов за " + (now - startedAt) + " мс · " + route);
                reportAt = now;
                reportDown = down;
                reportUp = up;
            } else if (status() == 3 && now - reportAt >= 15000) {
                long seconds = (now - reportAt) / 1000;
                long received = down - reportDown, sent = up - reportUp;
                event(title + " · за " + seconds + " с ↓ " + received + " Б ↑ " + sent + " Б"
                    + (sent > 0 && received == 0 ? " · нет входящего трафика" : ""));
                reportAt = now;
                reportDown = down;
                reportUp = up;
            }
            lastTime = now; lastDown = down; lastUp = up;
            ticker.postDelayed(this, 2000);
        }
    };
    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        NotificationManager manager = getSystemService(NotificationManager.class);
        manager.createNotificationChannel(new NotificationChannel("tunnel", "Подключение", NotificationManager.IMPORTANCE_LOW));
        startForeground(17, notification("Garlic", "Подключение…"));
        if (worker != null) return START_NOT_STICKY;
        String[] request = intent == null ? null : intent.getStringArrayExtra("request");
        if (request == null || request.length != 3) { stopSelf(); return START_NOT_STICKY; }
        route = intent.getStringExtra("route");
        stopping = false;
        reset();
        phase = 2;
        String device = getSharedPreferences("garlic",MODE_PRIVATE).getString("device",null);
        // Preserve the lease identity used by the installed legacy client.
        java.io.File legacy = new java.io.File(getFilesDir(),"garlic/client.device.json");
        if (legacy.isFile() && legacy.length() <= 65536) {
            try {
                String saved = new org.json.JSONObject(new String(java.nio.file.Files.readAllBytes(legacy.toPath()),java.nio.charset.StandardCharsets.UTF_8)).getString("device_id");
                device = UUID.fromString(saved).toString();
            } catch (Exception ignored) { }
        }
        if (device == null) {
            device = UUID.randomUUID().toString();
            getSharedPreferences("garlic",MODE_PRIVATE).edit().putString("device",device).apply();
        }
        final String id = device;
        event("Запуск системного VPN");
        worker = new Thread(() -> {
            int outcome = -1;
            try {
                Builder b = new Builder().setSession("Garlic").setMtu(1500).addAddress("10.254.254.1",32)
                    .addRoute("0.0.0.0",0).addDnsServer("1.1.1.1").addDisallowedApplication(getPackageName());
                try (ParcelFileDescriptor tun = b.establish()) {
                    if (tun == null) event("Android не разрешил создать VPN");
                    else {
                        event("Android создал TUN");
                        outcome = keepConnected(tun.getFd(), request, id);
                        if (outcome == AUTHORIZATION_REQUIRED)
                            event("Устройство не авторизовано. Требуется повторный вход.");
                        else if (outcome == DEVICE_LIMIT)
                            event("Достигнут лимит привязанных устройств.");
                    }
                }
            } catch (Exception error) { event("Ошибка Android: "+error.getClass().getSimpleName());
            } finally {
                final int finalPhase = outcome == AUTHORIZATION_REQUIRED || outcome == DEVICE_LIMIT ? outcome : -1;
                new android.os.Handler(getMainLooper()).post(() -> {
                    ticker.removeCallbacks(sample);
                    worker = null;
                    phase = stopping ? 0 : finalPhase;
                    stopForeground(STOP_FOREGROUND_REMOVE);
                    stopSelf();
                });
            }
        }, "Garlic tunnel");
        String mode = request[2].startsWith("takeover-") ? request[2].substring(9) : request[2];
        selected = mode.startsWith("garlic") ? "Garlic" : mode.startsWith("trust") ? "TrustTunnel" : "Dev · HTTPS";
        previousText = "";
        lastDown = trafficBytes(true); lastUp = trafficBytes(false); lastTime = android.os.SystemClock.elapsedRealtime();
        startedAt = lastTime;
        reportedStart = -1;
        worker.start();
        ticker.post(sample);
        return START_NOT_STICKY;
    }
    private void event(String message) {
        VpnJournal.record(this, message);
    }

    private int keepConnected(int fd, String[] request, String device) throws InterruptedException {
        int attempt = 0;
        int failures = 0;
        String directory = getFilesDir().getAbsolutePath();
        while (!stopping) {
            long started = android.os.SystemClock.elapsedRealtime();
            startedAt = started;
            phase = attempt == 0 ? 2 : RECONNECTING;
            int outcome = runTunnel(fd, request[0], request[1], device, directory, request[2], attempt);
            if (stopping) return 0;
            if (outcome == AUTHORIZATION_REQUIRED || outcome == DEVICE_LIMIT || outcome == CONFIGURATION_ERROR) return outcome;
            long lastReady = readyAt;
            if (lastReady >= started && android.os.SystemClock.elapsedRealtime() - lastReady >= 30000) failures = 0;
            int delay = Math.min(30, 1 << Math.min(failures++, 5));
            if (outcome == DEVICE_IN_USE) event("Временная сессия устройства отклонена. Запрашиваем новую.");
            event("Связь прервана. Повтор через " + delay + " с.");
            phase = RECONNECTING;
            synchronized (retrySignal) {
                long deadline = android.os.SystemClock.elapsedRealtime() + delay * 1000L;
                while (!stopping) {
                    long remaining = deadline - android.os.SystemClock.elapsedRealtime();
                    if (remaining <= 0) break;
                    retrySignal.wait(remaining);
                }
            }
            attempt++;
        }
        return 0;
    }

    void end() {
        stopping = true;
        phase = 4;
        halt();
        synchronized (retrySignal) { retrySignal.notifyAll(); }
    }
    @Override public void onRevoke() {end(); super.onRevoke();}
    @Override public void onDestroy() {
        ticker.removeCallbacks(sample);
        if (worker != null) end();
        super.onDestroy();
    }
}
