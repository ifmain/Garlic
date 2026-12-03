package org.garlic.mobile;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.provider.Settings;
import android.widget.Toast;
import org.json.JSONArray;
import org.json.JSONObject;
import java.io.*;
import java.net.*;
import java.security.MessageDigest;
import java.util.Arrays;
import java.util.concurrent.atomic.AtomicBoolean;

final class GarlicUpdate {
    private static final String RELEASES = "https://api.github.com/repos/ifmain/Garlic/releases?per_page=50";
    private static final AtomicBoolean busy = new AtomicBoolean();
    private static HttpURLConnection connect(String address) throws IOException {
        HttpURLConnection conn = (HttpURLConnection)new URL(address).openConnection();
        conn.setConnectTimeout(15000);
        conn.setReadTimeout(30000);
        conn.setRequestProperty("User-Agent", "Garlic-Android-Updater");
        return conn;
    }
    static void start(Activity activity, boolean includePrereleases) {
        if (!busy.compareAndSet(false, true)) return;
        Toast.makeText(activity, "Проверяем обновления…", Toast.LENGTH_SHORT).show();
        new Thread(() -> {
            try {
                PackageManager pm = activity.getPackageManager();
                PackageInfo installed = pm.getPackageInfo(activity.getPackageName(), PackageManager.GET_SIGNATURES);
                HttpURLConnection index = connect(RELEASES);
                ByteArrayOutputStream data = new ByteArrayOutputStream();
                try (InputStream input = index.getInputStream()) {
                    copy(input, data, 4L << 20, null);
                } finally { index.disconnect(); }
                JSONArray releases = new JSONArray(data.toString("UTF-8"));
                JSONObject selected = null;
                String selectedVersion = installed.versionName;
                String selectedTag = null;
                for (int i = 0; i < releases.length(); i++) {
                    JSONObject release = releases.getJSONObject(i);
                    if (release.optBoolean("draft") || (!includePrereleases && release.optBoolean("prerelease"))) continue;
                    String tag = release.getString("tag_name");
                    if (!tag.matches("alpha-[0-9]+[.][0-9]+[.][0-9]+")) continue;
                    String version = tag.substring(6);
                    if (!newer(version, selectedVersion)) continue;
                    JSONArray assets = release.getJSONArray("assets");
                    for (int j = 0; j < assets.length(); j++) {
                        JSONObject asset = assets.getJSONObject(j);
                        if (!"garlic-alpha.apk".equals(asset.optString("name"))) continue;
                        selected = asset;
                        selectedTag = tag;
                        selectedVersion = version;
                        break;
                    }
                }
                if (selected == null) {
                    busy.set(false);
                    message(activity, "Для выбранного канала обновлений нет.");
                    return;
                }
                final JSONObject asset = selected;
                final String tag = selectedTag;
                activity.runOnUiThread(() -> {
                    if (activity.isFinishing() || activity.isDestroyed()) {
                        busy.set(false);
                        return;
                    }
                    AlertDialog prompt = new AlertDialog.Builder(activity).setTitle("Garlic " + tag.substring(6))
                        .setMessage("Скачать и установить обновление?")
                        .setNegativeButton("Позже", (dialog, which) -> busy.set(false))
                        .setPositiveButton("Обновить", (dialog, which) -> download(activity, installed, tag, asset))
                        .create();
                    prompt.setOnCancelListener(dialog -> busy.set(false));
                    prompt.show();
                });
            } catch (Exception e) {
                busy.set(false);
                message(activity, "Не удалось проверить обновления: " + e.getMessage());
            }
        }, "garlic-update-check").start();
    }
    private static boolean newer(String candidate, String installed) {
        String[] a = candidate.split("[.]"), b = installed.split("-")[0].split("[.]");
        for (int i = 0; i < 3; i++) {
            int v = Integer.compare(Integer.parseInt(a[i]), i < b.length ? Integer.parseInt(b[i]) : 0);
            if (v != 0) return v > 0;
        }
        return false;
    }
    private static long copy(InputStream input, OutputStream out, long limit, MessageDigest digest) throws IOException {
        byte[] buffer = new byte[65536];
        long total = 0;
        int n;
        while ((n = input.read(buffer)) != -1) {
            total += n;
            if (total > limit) throw new IOException("Слишком большой файл");
            if (digest != null) digest.update(buffer, 0, n);
            out.write(buffer, 0, n);
        }
        return total;
    }
    private static void download(Activity activity, PackageInfo installed, String tag, JSONObject asset) {
        message(activity, "Скачиваем обновление…");
        new Thread(() -> {
            File tmp = new File(activity.getCacheDir(), "garlic-update.part");
            try {
                String url = "https://github.com/ifmain/Garlic/releases/download/" + tag + "/garlic-alpha.apk";
                long size = asset.getLong("size");
                if (size <= 0 || size > (256L << 20)) throw new IOException("Некорректный размер APK");
                MessageDigest hash = MessageDigest.getInstance("SHA-256");
                HttpURLConnection conn = connect(url);
                try (InputStream input = conn.getInputStream(); OutputStream out = new FileOutputStream(tmp)) {
                    if (copy(input, out, size, hash) != size) throw new IOException("Загрузка прервана");
                } finally { conn.disconnect(); }
                StringBuilder hex = new StringBuilder("sha256:");
                for (byte b : hash.digest()) hex.append(String.format(java.util.Locale.ROOT, "%02x", b & 255));
                if (!hex.toString().equals(asset.getString("digest"))) throw new IOException("Контрольная сумма APK отличается");
                PackageInfo apk = activity.getPackageManager().getPackageArchiveInfo(tmp.getPath(), PackageManager.GET_SIGNATURES);
                if (apk == null || !installed.packageName.equals(apk.packageName) || installed.signatures == null ||
                    installed.signatures.length == 0 || !Arrays.equals(installed.signatures, apk.signatures) ||
                    apk.versionCode <= installed.versionCode || !tag.equals("alpha-" + apk.versionName))
                    throw new IOException("Пакет, версия или подпись APK не совпадают");
                android.system.Os.rename(tmp.getPath(), UpdateProvider.apk(activity).getPath());
                activity.runOnUiThread(() -> install(activity));
            } catch (Exception e) { message(activity, "Не удалось обновить Garlic: " + e.getMessage()); }
            finally { tmp.delete(); busy.set(false); }
        }, "garlic-update-download").start();
    }
    static void install(Activity activity) {
        try {
            if (!activity.getPackageManager().canRequestPackageInstalls()) {
                activity.startActivityForResult(new Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Uri.parse("package:" + activity.getPackageName())), 8217);
                return;
            }
            activity.startActivity(new Intent(Intent.ACTION_VIEW).setDataAndType(UpdateProvider.uri(activity),
                "application/vnd.android.package-archive").addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION));
        } catch (RuntimeException e) { message(activity, "Не удалось открыть установщик Android."); }
    }
    private static void message(Activity activity, String text) {
        activity.runOnUiThread(() -> Toast.makeText(activity, text, Toast.LENGTH_LONG).show());
    }
}
