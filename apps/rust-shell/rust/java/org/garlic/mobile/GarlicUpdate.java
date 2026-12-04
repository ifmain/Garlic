package org.garlic.mobile;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.Intent;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.res.ColorStateList;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.provider.Settings;
import android.view.Window;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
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
    private static HttpURLConnection connect(GarlicActivity activity, String address, boolean download) throws IOException {
        int port = activity.updateProxyPort();
        Proxy proxy = port > 0 ? new Proxy(Proxy.Type.HTTP, new InetSocketAddress("127.0.0.1", port)) : Proxy.NO_PROXY;
        HttpURLConnection conn = (HttpURLConnection)new URL(address).openConnection(proxy);
        conn.setConnectTimeout(4500);
        conn.setReadTimeout(download ? 30000 : 8000);
        conn.setRequestProperty("User-Agent", "Garlic-Android-Updater");
        return conn;
    }
    private static final long CHECK_INTERVAL_MS = 3600000;
    private static volatile long lastCheck = -CHECK_INTERVAL_MS;
    private static volatile boolean lastChannel;
    private static volatile int lastProxyPort;
    private static AlertDialog dialog;
    private static volatile Offer offer;
    private static volatile int percent = -1;
    private static final class Offer {
        final PackageInfo installed;
        final String tag;
        final JSONObject asset;
        final boolean preview, important;
        Offer(PackageInfo installed,String tag,JSONObject asset,boolean preview,boolean important) {
            this.installed=installed; this.tag=tag; this.asset=asset; this.preview=preview; this.important=important;
        }
    }
    static void stopped() {
        if (dialog != null) dialog.dismiss();
        dialog=null;
    }
    private static int dp(Activity activity, int value) {
        return Math.round(value * activity.getResources().getDisplayMetrics().density);
    }
    private static void showPanel(Activity activity, AlertDialog panel, boolean dark) {
        panel.show();
        Window window = panel.getWindow();
        if (window == null) return;
        GradientDrawable surface = new GradientDrawable();
        surface.setColor(dark ? 0xff242424 : 0xffffffff);
        surface.setCornerRadius(dp(activity, 22));
        surface.setStroke(dp(activity, 1), dark ? 0xff464646 : 0xffdedede);
        window.setBackgroundDrawable(surface);
        int width = activity.getWindow().getDecorView().getWidth();
        if (width > dp(activity, 48)) {
            window.setLayout(Math.min(width - dp(activity, 40), dp(activity, 460)),
                android.view.ViewGroup.LayoutParams.WRAP_CONTENT);
        }
        for (int action : new int[]{AlertDialog.BUTTON_POSITIVE, AlertDialog.BUTTON_NEGATIVE}) {
            if (panel.getButton(action) != null) panel.getButton(action).setTextColor(dark ? -1 : 0xff222222);
        }
    }
    private static boolean present(GarlicActivity activity, boolean channel) {
        if (activity.isFinishing() || activity.isDestroyed() || !activity.hasWindowFocus()) return false;
        if (dialog!=null && dialog.isShowing()) return true;
        boolean dark=(activity.getResources().getConfiguration().uiMode & 48)==32;
        AlertDialog.Builder builder=new AlertDialog.Builder(activity,dark?android.R.style.Theme_Material_Dialog_Alert:android.R.style.Theme_Material_Light_Dialog_Alert);
        if (percent>=0) {
            ProgressBar bar = new ProgressBar(activity, null, android.R.attr.progressBarStyleHorizontal);
            bar.setProgressTintList(ColorStateList.valueOf(dark ? -1 : 0xff222222));
            bar.setProgressBackgroundTintList(ColorStateList.valueOf(dark ? 0xff484848 : 0xffe6e6e6));
            LinearLayout content = new LinearLayout(activity);
            content.setPadding(dp(activity, 24), dp(activity, 12), dp(activity, 24), dp(activity, 22));
            content.addView(bar, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(activity, 6)));
            AlertDialog progress = builder.setTitle("Скачиваем обновление").setView(content)
                .setNegativeButton("Свернуть", null).create();
            dialog = progress;
            showPanel(activity, progress, dark);
            bar.post(new Runnable(){public void run(){
                if(!progress.isShowing()) return;
                int value=percent;
                if(value<0){progress.dismiss();return;}
                bar.setProgress(value); progress.setTitle("Скачиваем обновление · "+value+" %");bar.postDelayed(this,150);
            }});
            return true;
        }
        Offer item=offer;
        if(item==null || (!channel && item.preview)) return false;
        builder.setTitle(item.important?"Важное обновление":"Доступно обновление")
            .setMessage("Garlic "+item.installed.versionName+" → "+item.tag.substring(6))
            .setPositiveButton("Скачать",(d,w)->{
                if (!busy.compareAndSet(false,true)) return;
                percent=0;
                activity.getWindow().getDecorView().post(()->present(activity,channel));
                download(activity,item.installed,item.tag,item.asset,item.preview,item.important);
            }).setNegativeButton("Позже", null);
        dialog=builder.create();
        showPanel(activity, dialog, dark);
        return true;
    }
    static void automatic(GarlicActivity activity) {
        boolean channel = activity.includePrereleases();
        if (!readyVersion(activity, channel).isEmpty()) return;
        if (channel != lastChannel || activity.updateProxyPort() != lastProxyPort
                || android.os.SystemClock.elapsedRealtime() - lastCheck >= CHECK_INTERVAL_MS)
            start(activity, channel, true);
    }
    static void start(GarlicActivity activity, boolean channel) {
        if (!showReady(activity, channel) && !present(activity, channel)) start(activity, channel, false);
    }

    private static String readyVersion(GarlicActivity activity, boolean channel) {
        android.content.SharedPreferences prefs = activity.getSharedPreferences("updates", Activity.MODE_PRIVATE);
        String version = prefs.getString("readyVersion", "");
        if ((!channel && prefs.getBoolean("readyPreview", false)) || !newer(version, activity.installedVersion())
                || !UpdateProvider.apk(activity).isFile()) return "";
        return version;
    }

    static String banner(GarlicActivity activity) {
        int progress = percent;
        if (progress >= 0) return "Скачиваем обновление · " + progress + " %";
        boolean channel = activity.includePrereleases();
        String version = readyVersion(activity, channel);
        if (!version.isEmpty()) {
            boolean important = activity.getSharedPreferences("updates", Activity.MODE_PRIVATE).getBoolean("readyImportant", false);
            return (important ? "Важное обновление готово" : "Обновление готово") + " · " + version;
        }
        Offer item = offer;
        if (item == null || (!channel && item.preview)) return "";
        return (item.important ? "Важное обновление" : "Доступно обновление") + " · " + item.tag.substring(6);
    }

    private static boolean showReady(GarlicActivity activity, boolean channel) {
        String version = readyVersion(activity, channel);
        if (version.isEmpty()) return false;
        android.content.SharedPreferences prefs = activity.getSharedPreferences("updates", Activity.MODE_PRIVATE);
        boolean important = prefs.getBoolean("readyImportant",false);
        if (activity.isFinishing() || activity.isDestroyed() || !activity.hasWindowFocus()) return false;
        if (dialog != null && dialog.isShowing()) return true;
        boolean dark = (activity.getResources().getConfiguration().uiMode & 48) == 32;
        AlertDialog.Builder builder = new AlertDialog.Builder(activity, dark ? android.R.style.Theme_Material_Dialog_Alert : android.R.style.Theme_Material_Light_Dialog_Alert)
            .setTitle(important ? "Важное обновление" : "Обновление готово")
            .setMessage("Garlic " + activity.installedVersion() + " → " + version + "\n\nНовая версия загружена на устройство.")
            .setPositiveButton("Установить", (d,w) -> install(activity))
            .setNegativeButton("Позже", null);
        dialog=builder.create();
        showPanel(activity, dialog, dark);
        return true;
    }
    private static void start(GarlicActivity activity, boolean includePrereleases, boolean silent) {
        if (!busy.compareAndSet(false, true)) return;
        lastChannel = includePrereleases;
        lastProxyPort = activity.updateProxyPort();
        lastCheck = android.os.SystemClock.elapsedRealtime();
        if (!silent) Toast.makeText(activity, "Проверяем обновления…", Toast.LENGTH_SHORT).show();
        new Thread(() -> {
            try {
                PackageManager pm = activity.getPackageManager();
                PackageInfo installed = pm.getPackageInfo(activity.getPackageName(), PackageManager.GET_SIGNATURES);
                HttpURLConnection index = connect(activity, RELEASES, false);
                ByteArrayOutputStream data = new ByteArrayOutputStream();
                try (InputStream input = index.getInputStream()) {
                    copy(input, data, 4L << 20, null);
                } finally { index.disconnect(); }
                JSONArray releases = new JSONArray(data.toString("UTF-8"));
                boolean important=false, preview=false;
                JSONObject selected = null;
                String selectedVersion = installed.versionName;
                String selectedTag = null;
                for (int i = 0; i < releases.length(); i++) {
                    JSONObject release = releases.getJSONObject(i);
                    if (release.optBoolean("draft") || (!includePrereleases && release.optBoolean("prerelease"))) continue;
                    String tag = release.getString("tag_name");
                    if (!tag.matches("alpha-[0-9]+[.][0-9]+[.][0-9]+")) continue;
                    String version = tag.substring(6);
                    if (!newer(version, installed.versionName)) continue;
                    JSONArray assets = release.getJSONArray("assets");
                    for (int j = 0; j < assets.length(); j++) {
                        JSONObject asset = assets.getJSONObject(j);
                        if (!"garlic-alpha.apk".equals(asset.optString("name"))) continue;
                        if (java.util.Arrays.asList(release.optString("body").split("\\R")).stream().anyMatch(line -> line.trim().equals("<!-- garlic:update-required -->"))) important=true;
                        if (!newer(version, selectedVersion)) break;
                        preview = release.optBoolean("prerelease");
                        selected = asset;
                        selectedTag = tag;
                        selectedVersion = version;
                        break;
                    }
                }
                if (selected == null) {
                    if (offer != null && (!offer.preview || includePrereleases)) offer = null;
                    busy.set(false);
                    if (!silent) message(activity, "Для выбранного канала обновлений нет.");
                    return;
                }
                final JSONObject asset = selected;
                final String tag = selectedTag;
                offer=new Offer(installed,tag,asset,preview,important);
                busy.set(false);
                if (!silent) activity.runOnUiThread(() -> present(activity, activity.includePrereleases()));
            } catch (Exception e) {
                busy.set(false);
                if (!silent) message(activity, "Не удалось проверить обновления: " + e.getMessage());
            }
        }, "garlic-update-check").start();
    }
    private static boolean newer(String candidate, String installed) {
        if (candidate == null || installed == null) return false;
        String[] a = candidate.split("[.]", -1), b = installed.split("-", 2)[0].split("[.]", -1);
        if (a.length != 3 || b.length != 3) return false;
        int comparison = 0;
        try {
            for (int i = 0; i < 3; i++) {
                int order = Integer.compareUnsigned(Integer.parseUnsignedInt(a[i]), Integer.parseUnsignedInt(b[i]));
                if (comparison == 0) comparison = order;
            }
        } catch (NumberFormatException ignored) { return false; }
        return comparison > 0;
    }
    private static long copy(InputStream input, OutputStream out, long limit, MessageDigest digest) throws IOException {
        byte[] buffer = new byte[65536];
        long total = 0;
        int n;
        while ((n = input.read(buffer)) != -1) {
            total += n;
            if (total > limit) throw new IOException("Слишком большой файл");
            if (digest != null) { digest.update(buffer, 0, n); percent=(int)(total*100/limit); }
            out.write(buffer, 0, n);
        }
        return total;
    }
    private static void download(GarlicActivity activity, PackageInfo installed, String tag, JSONObject asset, boolean preview, boolean important) {
        new Thread(() -> {
            File tmp = new File(activity.getCacheDir(), "garlic-update-download.apk");
            try {
                android.content.SharedPreferences prefs=activity.getSharedPreferences("updates",Activity.MODE_PRIVATE);
                if (tag.substring(6).equals(prefs.getString("readyVersion","")) && UpdateProvider.apk(activity).isFile()) {
                    prefs.edit().putBoolean("readyImportant",important).putBoolean("readyPreview",preview).apply();
                    offer = null;
                    return;
                }
                String url = "https://github.com/ifmain/Garlic/releases/download/" + tag + "/garlic-alpha.apk";
                long size = asset.getLong("size");
                if (size <= 0 || size > (256L << 20)) throw new IOException("Некорректный размер APK");
                MessageDigest hash = MessageDigest.getInstance("SHA-256");
                HttpURLConnection conn = connect(activity, url, true);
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
                prefs.edit().putString("readyVersion",tag.substring(6)).putBoolean("readyPreview",preview).putBoolean("readyImportant",important).apply();
                offer = null;
            } catch (Exception e) { message(activity, "Не удалось обновить Garlic: " + e.getMessage()); }
            finally {
                tmp.delete();
                percent = -1;
                busy.set(false);
            }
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
