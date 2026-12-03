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
    static volatile GarlicVpn instance;
    static volatile int phase;
    private static native void reset();
    private static native void halt();
    private static native boolean ready();
    private native boolean runTunnel(int fd, String origin, String key, String device, String directory);
    private Thread worker;
    private boolean stopping;
    static int status() {return phase == 2 && ready() ? 3 : phase;}
    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        NotificationManager manager = getSystemService(NotificationManager.class);
        manager.createNotificationChannel(new NotificationChannel("tunnel", "Подключение", NotificationManager.IMPORTANCE_LOW));
        startForeground(17, new Notification.Builder(this,"tunnel").setSmallIcon(android.R.drawable.ic_lock_lock)
            .setContentTitle("Garlic · TrustTunnel").setOngoing(true).build());
        if (worker != null) return START_NOT_STICKY;
        String[] request = GarlicActivity.takeRequest();
        if (request == null) { stopSelf(); return START_NOT_STICKY; }
        instance = this;
        stopping = false;
        reset();
        phase = 2;
        String device = getSharedPreferences("garlic",MODE_PRIVATE).getString("device",null);
        if (device == null) {
            device = UUID.randomUUID().toString();
            getSharedPreferences("garlic",MODE_PRIVATE).edit().putString("device",device).apply();
        }
        final String id = device;
        worker = new Thread(() -> {
            try {
                Builder b = new Builder().setSession("Garlic").setMtu(1500).addAddress("10.254.254.1",32)
                    .addRoute("0.0.0.0",0).addDnsServer("1.1.1.1").addDisallowedApplication(getPackageName());
                try (ParcelFileDescriptor tun = b.establish()) {
                    if (tun != null) runTunnel(tun.getFd(), request[0], request[1], id, getFilesDir().getAbsolutePath());
                }
            } catch (Exception ignored) {
            } finally {
                new android.os.Handler(getMainLooper()).post(() -> {
                    worker = null;
                    phase = stopping ? 0 : -1;
                    instance = null;
                    stopSelf();
                });
            }
        }, "Garlic tunnel");
        worker.start();
        return START_NOT_STICKY;
    }
    void end() {stopping = true; phase = 4; halt();}
    @Override public void onRevoke() {end(); super.onRevoke();}
    @Override public void onDestroy() {
        if (worker != null) end();
        super.onDestroy();
    }
}
