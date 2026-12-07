package org.bmcbl.android;

import android.app.Activity;
import android.content.ClipData;
import android.content.ContentResolver;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.provider.OpenableColumns;
import java.io.InputStream;
import java.io.OutputStream;
import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.util.ArrayList;
import java.util.LinkedHashSet;
import java.util.Set;

/** Bridges SAF documents to local files for GPUI's PathBuf-based import API. */
final class DocumentPicker {
    static final int REQUEST = 4126;
    static final int EXPORT = 4127;
    private static final long MAX_BYTES = 512L * 1024 * 1024;

    static final class SelectionException extends IOException {
        SelectionException(String message) { super(message); }
    }

    static Intent choose(boolean multiple, String[] extensions) {
        Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        i.addCategory(Intent.CATEGORY_OPENABLE);
        final Set<String> mimes = new LinkedHashSet<>();
        for (String extension : extensions) {
            final String mime = android.webkit.MimeTypeMap.getSingleton()
                .getMimeTypeFromExtension(extension.toLowerCase(java.util.Locale.ROOT));
            if (mime == null || "application/octet-stream".equals(mime)) {
                // Minecraft and plugin files often have provider-specific MIME types.
                mimes.clear();
                break;
            }
            mimes.add(mime);
        }
        i.setType(mimes.size() == 1 ? mimes.iterator().next() : "*/*");
        if (isGamePackageSelection(extensions) || isNativeModSelection(extensions)) {
            // APKS and .so providers may use generic or inconsistent MIME types. Check the suffix after selection.
            i.setType("*/*");
            return i.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multiple);
        }
        if (mimes.size() > 1) i.putExtra(Intent.EXTRA_MIME_TYPES, mimes.toArray(new String[0]));
        i.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multiple);
        return i;
    }

    static String[] importSelected(Activity activity, Intent data, String[] extensions) throws IOException {
        final Set<Uri> uris = new LinkedHashSet<>();
        final ClipData clip = data.getClipData();
        if (clip != null) {
            if (clip.getItemCount() > 32) throw new SelectionException("Select no more than 32 documents");
            for (int i = 0; i < clip.getItemCount(); i++) {
                Uri uri = clip.getItemAt(i).getUri();
                if (uri != null) uris.add(uri);
            }
        }
        if (data.getData() != null) uris.add(data.getData());
        if (uris.isEmpty()) return null;
        if (uris.size() > 32) throw new SelectionException("Select no more than 32 documents");

        final ContentResolver resolver = activity.getContentResolver();
        final ArrayList<String> names = new ArrayList<>(uris.size());
        for (Uri uri : uris) {
            if (!ContentResolver.SCHEME_CONTENT.equals(uri.getScheme())) {
                throw new IOException("Document picker did not return a content URI");
            }
            final String name = documentName(resolver, uri);
            if (!hasExtension(name, extensions)) {
                throw new SelectionException("Allowed file types: " + String.join(", ", extensions));
            }
            names.add(name);
        }
        final Path root = Files.createDirectories(activity.getFilesDir().toPath().resolve("gpui-import"));
        final Path batch = Files.createTempDirectory(root, "batch-");
        final ArrayList<Path> outputs = new ArrayList<>();
        final long maxBytes = isGamePackageSelection(extensions) ? 2L * 1024 * 1024 * 1024
                : isNativeModSelection(extensions) ? 128L * 1024 * 1024 : MAX_BYTES;
        long total = 0;
        int index = 0;
        boolean complete = false;
        try {
            for (Uri uri : uris) {
                String filename = names.get(index++);
                Path destination = batch.resolve(filename);
                for (int i = 2; Files.exists(destination); ++i) destination = batch.resolve(i + "-" + filename);
                outputs.add(destination);
                try (InputStream in = resolver.openInputStream(uri);
                     OutputStream out = Files.newOutputStream(destination, StandardOpenOption.CREATE_NEW)) {
                    if (in == null) throw new IOException("The selected document could not be opened");
                    byte[] buffer = new byte[128 * 1024];
                    int count;
                    while ((count = in.read(buffer)) != -1) {
                        total += count;
                        if (total > maxBytes) throw new SelectionException("Selected documents exceed " + (maxBytes >> 20) + " MiB");
                        out.write(buffer,0,count);
                    }
                }
            }
            complete = true;
            return outputs.stream().map(Path::toString).toArray(String[]::new);
        } finally {
            if (!complete) {
                for (Path path : outputs) {
                    try { Files.deleteIfExists(path); } catch (IOException ignored) {}
                }
                try { Files.deleteIfExists(batch); } catch (IOException ignored) {}
            }
        }
    }

    static Intent create(String name, String mime) {
        return new Intent(Intent.ACTION_CREATE_DOCUMENT)
            .addCategory(Intent.CATEGORY_OPENABLE)
            .setType(mime)
            .putExtra(Intent.EXTRA_TITLE, name);
    }

    static String export(Activity activity, Path source, Uri destination, String suggestedName) throws IOException {
        if (!ContentResolver.SCHEME_CONTENT.equals(destination.getScheme())) {
            throw new IOException("Document picker did not return a content URI");
        }
        final ContentResolver resolver = activity.getContentResolver();
        try (InputStream in = Files.newInputStream(source);
             OutputStream out = resolver.openOutputStream(destination, "w")) {
            if (out == null) throw new IOException("The selected document could not be written");
            byte[] buffer = new byte[32 * 1024];
            int count;
            while ((count = in.read(buffer)) != -1) out.write(buffer, 0, count);
        } catch (IOException | RuntimeException error) {
            // ACTION_CREATE_DOCUMENT creates a new document, not an overwrite.
            try { android.provider.DocumentsContract.deleteDocument(resolver, destination); }
            catch (IOException | RuntimeException ignored) {}
            throw error;
        }
        try {
            String displayName = documentName(resolver, destination);
            return "document".equals(displayName) ? suggestedName : displayName;
        } catch (RuntimeException ignored) {
            return suggestedName;
        }
    }

    private static boolean isGamePackageSelection(String[] extensions) {
        return extensions.length == 2 && "apk".equals(extensions[0]) && "apks".equals(extensions[1]);
    }

    private static boolean isNativeModSelection(String[] extensions) {
        return extensions.length == 1 && "so".equals(extensions[0]);
    }

    private static boolean hasExtension(String name, String[] extensions) {
        if (extensions.length == 0) return true;
        final int dot = name.lastIndexOf('.');
        if (dot <= 0) return false;
        final String suffix = name.substring(dot + 1);
        for (String extension : extensions) if (suffix.equalsIgnoreCase(extension)) return true;
        return false;
    }

    private static String documentName(ContentResolver resolver, Uri uri) {
        try (Cursor cursor = resolver.query(uri, new String[]{ OpenableColumns.DISPLAY_NAME }, null, null, null)) {
            if (cursor != null && cursor.moveToFirst() && !cursor.isNull(0)) {
                final String candidate = cursor.getString(0).replaceAll("[\\\\/\\p{Cntrl}]", "_");
                if (!candidate.isEmpty() && !candidate.equals(".") && !candidate.equals("..")
                    && candidate.getBytes(java.nio.charset.StandardCharsets.UTF_8).length <= 200) {
                    return candidate;
                }
            }
        }
        return "document";
    }

    private DocumentPicker() {}
}
