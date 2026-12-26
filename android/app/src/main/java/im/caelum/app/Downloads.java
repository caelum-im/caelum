// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.
package im.caelum.app;

import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.provider.MediaStore;
import android.util.Log;
import android.webkit.MimeTypeMap;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

/**
 * Puts files the user saves into their downloads, as Android has no dialog
 * that asks where. Called from Rust on any thread.
 */
public final class Downloads {
    private Downloads() {}

    /**
     * Copies the file at {@code path} into the downloads under {@code name}
     * and returns where it went, to tell the user.
     */
    public static String save(String path, String name) throws IOException {
        Context context = MainActivity.appContext();
        if (context == null) throw new IOException("no context");
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                return toMediaStore(context, new File(path), name);
            }
            return toAppFolder(context, new File(path), name);
        } catch (IOException | RuntimeException e) {
            Log.e(BuildConfig.FLAVOR, "saving " + name + " to the downloads", e);
            throw e;
        }
    }

    /** Android 10 and later: the shared Downloads, through the media store. */
    private static String toMediaStore(Context context, File file, String name)
            throws IOException {
        ContentResolver resolver = context.getContentResolver();
        ContentValues values = new ContentValues();
        values.put(MediaStore.Downloads.DISPLAY_NAME, name);
        String mime = mimeType(name);
        if (mime != null) values.put(MediaStore.Downloads.MIME_TYPE, mime);
        // Hidden from other apps until the copy is complete.
        values.put(MediaStore.Downloads.IS_PENDING, 1);
        Uri uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values);
        if (uri == null) throw new IOException("the downloads refused the file");
        try (InputStream in = new FileInputStream(file);
                OutputStream out = resolver.openOutputStream(uri)) {
            if (out == null) throw new IOException("cannot write to the downloads");
            copy(in, out);
        } catch (IOException | RuntimeException e) {
            resolver.delete(uri, null, null);
            throw e;
        }
        values.clear();
        values.put(MediaStore.Downloads.IS_PENDING, 0);
        resolver.update(uri, values, null, null);
        return "Downloads";
    }

    /**
     * Android 8 and 9: the shared Downloads would need a storage permission,
     * so the app's own downloads folder, which file managers show.
     */
    private static String toAppFolder(Context context, File file, String name)
            throws IOException {
        File dir = context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS);
        if (dir == null) throw new IOException("no shared storage");
        File target = unused(dir, name.replace('/', '_'));
        try (InputStream in = new FileInputStream(file);
                OutputStream out = new FileOutputStream(target)) {
            copy(in, out);
        }
        return dir.getAbsolutePath();
    }

    /** {@code name} in {@code dir}, numbered like "photo (2).jpg" if taken. */
    private static File unused(File dir, String name) {
        File file = new File(dir, name);
        int dot = name.lastIndexOf('.');
        String stem = dot > 0 ? name.substring(0, dot) : name;
        String extension = dot > 0 ? name.substring(dot) : "";
        for (int n = 2; file.exists(); n++) {
            file = new File(dir, stem + " (" + n + ")" + extension);
        }
        return file;
    }

    private static String mimeType(String name) {
        int dot = name.lastIndexOf('.');
        if (dot < 0) return null;
        return MimeTypeMap.getSingleton()
                .getMimeTypeFromExtension(name.substring(dot + 1).toLowerCase());
    }

    private static void copy(InputStream in, OutputStream out) throws IOException {
        byte[] buffer = new byte[64 * 1024];
        int read;
        while ((read = in.read(buffer)) > 0) {
            out.write(buffer, 0, read);
        }
    }
}
