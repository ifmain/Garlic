package org.garlic.mobile;

import android.content.Context;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.RandomAccessFile;
import java.nio.channels.FileLock;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.text.SimpleDateFormat;
import java.util.Date;
import java.util.Locale;
import java.util.UUID;

final class VpnJournal {
    private static File log(Context context) {
        return new File(context.getFilesDir(), "vpn-events.log");
    }
    private static File diagnostics(Context context) {
        return new File(context.getFilesDir(), "connection-events.jsonl");
    }

    private static RandomAccessFile lockFile(Context context) throws IOException {
        return new RandomAccessFile(new File(context.getFilesDir(), "vpn-events.lock"), "rw");
    }

    static synchronized void record(Context context, String message) {
        try (RandomAccessFile file = lockFile(context); FileLock guard = file.getChannel().lock();
             FileOutputStream out = new FileOutputStream(log(context), log(context).length() < 32768)) {
            out.write((new Date() + "  " + message + "\n").getBytes(StandardCharsets.UTF_8));
        } catch (IOException ignored) { }
    }

    static synchronized void clear(Context context) throws IOException {
        try (RandomAccessFile file = lockFile(context); FileLock guard = file.getChannel().lock();
             FileOutputStream out = new FileOutputStream(log(context))) {
            out.getChannel().truncate(0);
            try (FileOutputStream structured = new FileOutputStream(diagnostics(context))) {
                structured.getChannel().truncate(0);
            }
        }
    }

    static synchronized File snapshot(Context context) throws IOException {
        String date = new SimpleDateFormat("yyyyMMdd-HHmmss", Locale.ROOT).format(new Date());
        File structured = diagnostics(context);
        boolean hasDiagnostics = structured.isFile() && structured.length() > 0;
        String name = "garlic-journal-" + date + "-" + UUID.randomUUID() + (hasDiagnostics ? ".jsonl" : ".txt");
        File target = new File(context.getCacheDir(), name);
        try (RandomAccessFile file = lockFile(context); FileLock guard = file.getChannel().lock()) {
            Files.copy((hasDiagnostics ? structured : log(context)).toPath(), target.toPath());
        }
        return target;
    }
}
