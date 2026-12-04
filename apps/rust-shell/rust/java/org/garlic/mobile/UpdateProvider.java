package org.garlic.mobile;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import java.io.File;
import java.io.FileNotFoundException;

public final class UpdateProvider extends ContentProvider {
    static File apk(Context context) { return new File(context.getCacheDir(), "garlic-update.apk"); }
    static Uri uri(Context context) {
        return Uri.parse("content://" + context.getPackageName() + ".updates/garlic-update.apk");
    }
    static Uri journalUri(Context context, String name) {
        return uri(context).buildUpon().path("/journal/" + name).build();
    }
    private File sharedFile(Uri input) {
        Context context = getContext();
        if (uri(context).equals(input)) return apk(context);
        String name = input.getLastPathSegment();
        if (name != null && name.matches("garlic-journal-[0-9]{8}-[0-9]{6}-[a-f0-9-]{36}\\.(txt|jsonl)")
            && journalUri(context, name).equals(input)) {
            return new File(context.getCacheDir(), name);
        }
        throw new IllegalArgumentException("Unknown shared file");
    }
    @Override public boolean onCreate() { return true; }
    @Override public String getType(Uri input) {
        return sharedFile(input).getName().endsWith(".apk")
            ? "application/vnd.android.package-archive" : "text/plain";
    }
    @Override public ParcelFileDescriptor openFile(Uri input, String mode) throws FileNotFoundException {
        if (!"r".equals(mode)) throw new FileNotFoundException();
        return ParcelFileDescriptor.open(sharedFile(input), ParcelFileDescriptor.MODE_READ_ONLY);
    }
    @Override public Cursor query(Uri input, String[] columns, String selection, String[] args, String order) {
        File file = sharedFile(input);
        if (columns == null) columns = new String[]{OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE};
        MatrixCursor cursor = new MatrixCursor(columns);
        MatrixCursor.RowBuilder row = cursor.newRow();
        for (String column : columns) {
            if (OpenableColumns.DISPLAY_NAME.equals(column)) row.add(file.getName());
            else if (OpenableColumns.SIZE.equals(column)) row.add(file.length());
            else row.add(null);
        }
        return cursor;
    }
    @Override public Uri insert(Uri u, ContentValues v) { throw new UnsupportedOperationException(); }
    @Override public int update(Uri u, ContentValues v, String s, String[] a) { throw new UnsupportedOperationException(); }
    @Override public int delete(Uri u, String s, String[] a) { throw new UnsupportedOperationException(); }
}
