// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.content.ActivityNotFoundException;
import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import android.util.Log;
import android.webkit.MimeTypeMap;

import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;

/**
 * Lends the app's downloaded attachments to the app the user opens them
 * in, read-only and one file at a time, as Android grants it. Only the
 * media cache is served, which holds images, videos and audio under names
 * the app chose.
 */
public class MediaProvider extends ContentProvider {
    private static final String AUTHORITY = BuildConfig.APPLICATION_ID + ".media";

    /** Where the Rust library keeps downloaded attachments. */
    private static File mediaDir(Context context) {
        return new File(context.getFilesDir(), BuildConfig.FLAVOR + "/media");
    }

    /**
     * Opens the file in an app that shows its type; null, or what to tell
     * the user. Called from Rust.
     */
    public static String open(String path, String mime) {
        Context context = MainActivity.appContext();
        MainActivity activity = MainActivity.current();
        if (context == null || activity == null) return BuildConfig.NAME + " is not ready";
        File file = new File(path);
        if (!inside(mediaDir(context), file)) return "This file cannot be opened";
        Uri uri = new Uri.Builder()
                .scheme("content")
                .authority(AUTHORITY)
                .appendPath(file.getName())
                .build();
        Intent intent = new Intent(Intent.ACTION_VIEW)
                .setDataAndType(uri, mime)
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        try {
            activity.startActivity(intent);
            return null;
        } catch (ActivityNotFoundException e) {
            return "No app on this device opens " + mime + " files";
        }
    }

    private static boolean inside(File dir, File file) {
        try {
            File parent = file.getCanonicalFile().getParentFile();
            return parent != null && parent.equals(dir.getCanonicalFile());
        } catch (IOException e) {
            return false;
        }
    }

    private File file(Uri uri) throws FileNotFoundException {
        String name = uri.getLastPathSegment();
        File dir = mediaDir(getContext());
        File file = name == null ? null : new File(dir, name);
        if (file == null || !inside(dir, file) || !file.isFile()) {
            throw new FileNotFoundException(String.valueOf(uri));
        }
        return file;
    }

    @Override public boolean onCreate() {
        return true;
    }

    @Override public ParcelFileDescriptor openFile(Uri uri, String mode)
            throws FileNotFoundException {
        if (!"r".equals(mode)) throw new FileNotFoundException("read-only");
        return ParcelFileDescriptor.open(file(uri), ParcelFileDescriptor.MODE_READ_ONLY);
    }

    @Override public String getType(Uri uri) {
        String name = uri.getLastPathSegment();
        int dot = name == null ? -1 : name.lastIndexOf('.');
        if (dot < 0) return null;
        return MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substring(dot + 1));
    }

    /** The name and size, which some viewers show or need. */
    @Override public Cursor query(Uri uri, String[] projection, String selection,
            String[] selectionArgs, String sortOrder) {
        File file;
        try {
            file = file(uri);
        } catch (FileNotFoundException e) {
            Log.w(BuildConfig.FLAVOR, "asked for a file that is not there: " + uri);
            return null;
        }
        String[] columns = {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE};
        MatrixCursor cursor = new MatrixCursor(columns, 1);
        cursor.addRow(new Object[] {file.getName(), file.length()});
        return cursor;
    }

    @Override public Uri insert(Uri uri, ContentValues values) {
        throw new UnsupportedOperationException("read-only");
    }

    @Override public int delete(Uri uri, String selection, String[] selectionArgs) {
        return 0;
    }

    @Override public int update(Uri uri, ContentValues values, String selection,
            String[] selectionArgs) {
        return 0;
    }
}
