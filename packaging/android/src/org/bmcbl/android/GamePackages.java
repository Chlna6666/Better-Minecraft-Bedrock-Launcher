package org.bmcbl.android;

import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.file.Files;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.HashSet;
import java.util.Objects;
import java.util.zip.CRC32;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;
import java.util.zip.ZipOutputStream;

/** Read-only inspection of complete staged package sets; this does not grant entitlement. */
final class GamePackages {
    private static final String MINECRAFT = "com.mojang.minecraftpe";
    private static final long MAX_BASE = 768L * 1024 * 1024;
    private static final long MAX_SPLIT = 1536L * 1024 * 1024;
    // Leave room under the Rust archive cap for the ZIP stream overhead.
    private static final long MAX_INSTALLED_BYTES = 2040L * 1024 * 1024;
    private final Context context;

    GamePackages(Context context) { this.context = context; }

    private PackageInfo installedInfo() throws PackageManager.NameNotFoundException {
        return context.getPackageManager().getPackageInfo(MINECRAFT,
            android.os.Build.VERSION.SDK_INT >= 28
                ? PackageManager.GET_SIGNING_CERTIFICATES : PackageManager.GET_SIGNATURES);
    }

    private static long versionCode(PackageInfo info) {
        return android.os.Build.VERSION.SDK_INT >= 28 ? info.getLongVersionCode() : info.versionCode;
    }

    String[] installed() {
        try {
            PackageInfo info = installedInfo();
            return new String[] {
                info.versionName == null ? Long.toString(versionCode(info)) : info.versionName,
                Long.toString(versionCode(info)), fingerprint(info)
            };
        } catch (PackageManager.NameNotFoundException ignored) {
            return null;
        }
    }

    boolean openPlayGames() {
        final String playGames = "com.google.android.play.games";
        try {
            Intent intent = context.getPackageManager().getLaunchIntentForPackage(playGames);
            if (intent == null || intent.getComponent() == null
                    || !playGames.equals(intent.getComponent().getPackageName())) return false;
            context.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            return true;
        } catch (android.content.ActivityNotFoundException | SecurityException unavailable) {
            return false;
        }
    }

    /** PackageManager is the authority for the installed split set and its signing identity. */
    String[] stageInstalled(String destination, long expectedVersion, String requiredSigner) {
        final File output = new File(destination);
        try {
            PackageInfo before = installedInfo();
            if (versionCode(before) != expectedVersion) return new String[] {"changed"};
            if (!requiredSigner.equals(fingerprint(before))) return new String[] {"signer"};
            InstalledPart[] parts = installedParts(before);
            try (OutputStream file = Files.newOutputStream(output.toPath(),
                    java.nio.file.StandardOpenOption.CREATE_NEW, java.nio.file.StandardOpenOption.WRITE)) {
                if (parts.length == 1) {
                    copyInstalledPart(parts[0], file);
                } else {
                    try (ZipOutputStream zip = new ZipOutputStream(file)) {
                        zip.setLevel(0);
                        for (InstalledPart part : parts) {
                            ZipEntry entry = new ZipEntry(part.name);
                            entry.setTime(0L);
                            zip.putNextEntry(entry);
                            copyInstalledPart(part, zip);
                            zip.closeEntry();
                        }
                    }
                }
            }
            PackageInfo after = installedInfo();
            if (versionCode(after) != versionCode(before)
                    || !Objects.equals(after.versionName, before.versionName)
                    || after.lastUpdateTime != before.lastUpdateTime
                    || !requiredSigner.equals(fingerprint(after))) return new String[] {"changed"};
            InstalledPart[] current = installedParts(after);
            if (parts.length != current.length) return new String[] {"changed"};
            for (int i = 0; i < parts.length; i++) {
                if (!parts[i].name.equals(current[i].name)
                        || !parts[i].path.equals(current[i].path)
                        || !sameFile(parts[i].stat, current[i].stat)) return new String[] {"changed"};
            }
            return new String[] {"ok", before.versionName == null
                    ? Long.toString(expectedVersion) : before.versionName, Integer.toString(parts.length)};
        } catch (PackageManager.NameNotFoundException unavailable) {
            return new String[] {"missing"};
        } catch (SecurityException denied) {
            return new String[] {"denied"};
        } catch (IOException | android.system.ErrnoException unavailable) {
            return new String[] {"unavailable"};
        }
    }

    private static final class InstalledPart {
        final String name;
        final String path;
        final android.system.StructStat stat;

        InstalledPart(String name, String path) throws android.system.ErrnoException {
            this.name = name;
            this.path = path;
            this.stat = android.system.Os.lstat(path);
        }
    }

    private static InstalledPart[] installedParts(PackageInfo info)
            throws IOException, android.system.ErrnoException {
        if (!MINECRAFT.equals(info.packageName) || info.applicationInfo == null
                || info.applicationInfo.sourceDir == null) throw new IOException("Missing installed base");
        String[] paths = info.applicationInfo.splitSourceDirs;
        int count = paths == null ? 0 : paths.length;
        if (count > 63 || count != (info.splitNames == null ? 0 : info.splitNames.length)) {
            throw new IOException("Incomplete installed split set");
        }
        InstalledPart[] parts = new InstalledPart[count + 1];
        parts[0] = new InstalledPart("base.apk", info.applicationInfo.sourceDir);
        HashSet<String> names = new HashSet<>();
        HashSet<String> sources = new HashSet<>();
        names.add(parts[0].name);
        sources.add(parts[0].path);
        for (int i = 0; i < count; i++) {
            String name = new File(paths[i]).getName();
            if (!name.matches("[A-Za-z0-9_.-]{1,160}\\.apk")
                    || !names.add(name) || !sources.add(paths[i])) throw new IOException("Invalid installed split set");
            parts[i + 1] = new InstalledPart(name, paths[i]);
        }
        java.util.Arrays.sort(parts, 1, parts.length, (left, right) -> left.name.compareTo(right.name));
        long total = 0;
        for (InstalledPart part : parts) {
            long size = part.stat.st_size;
            if (!android.system.OsConstants.S_ISREG(part.stat.st_mode)
                    || size <= 0 || size > (part.name.equals("base.apk") ? MAX_BASE : MAX_SPLIT)
                    || size > MAX_INSTALLED_BYTES - total) {
                throw new IOException("Installed APK exceeds archive bounds");
            }
            total += size;
        }
        return parts;
    }

    private static boolean sameFile(android.system.StructStat expected, android.system.StructStat actual) {
        return expected.st_dev == actual.st_dev && expected.st_ino == actual.st_ino
                && expected.st_size == actual.st_size && expected.st_mtime == actual.st_mtime
                && expected.st_ctime == actual.st_ctime;
    }

    private static void copyInstalledPart(InstalledPart part, OutputStream output)
            throws IOException, android.system.ErrnoException {
        try (FileInputStream input = new FileInputStream(part.path)) {
            if (!sameFile(part.stat, android.system.Os.fstat(input.getFD()))) {
                throw new IOException("Installed APK changed");
            }
            byte[] buffer = new byte[128 * 1024];
            long remaining = part.stat.st_size;
            while (remaining != 0) {
                int count = input.read(buffer, 0, (int) Math.min(remaining, buffer.length));
                if (count < 0) throw new IOException("Truncated installed APK");
                output.write(buffer, 0, count);
                remaining -= count;
            }
            if (input.read() != -1 || !sameFile(part.stat, android.system.Os.fstat(input.getFD()))) {
                throw new IOException("Installed APK changed");
            }
        }
    }

    // Only the current system-installed build can be handed off. No archive is executable here.
    int launchInstalled(long expectedVersion, String requiredSigner) {
        try {
            PackageInfo info = installedInfo();
            if (expectedVersion != 0 && expectedVersion != versionCode(info)) return 2;
            if (!requiredSigner.equals(fingerprint(info))) return 3;
            Intent target = context.getPackageManager().getLaunchIntentForPackage(MINECRAFT);
            if (target == null || target.getComponent() == null
                    || !MINECRAFT.equals(target.getComponent().getPackageName())) return 4;
            context.startActivity(target.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            return 0;
        } catch (PackageManager.NameNotFoundException ignored) {
            return 1;
        } catch (android.content.ActivityNotFoundException ignored) {
            return 4;
        } catch (SecurityException denied) {
            android.util.Log.w("BMCBLAndroid", "System denied Minecraft activity handoff", denied);
            return 5;
        }
    }

    // The archive is a private copy made by SAF. Use the Android package parser
    // on a directory so it sees one base plus all splits, not just base.apk.
    String[] inspect(String path) throws IOException {
        final File source = new File(path);
        if (!source.getName().toLowerCase(java.util.Locale.ROOT).endsWith(".apks")) {
            return inspectPackage(source, 1);
        }
        try (ZipFile zip = new ZipFile(source)) {
            if (zip.size() < 2 || zip.size() > 64) return null;
            HashSet<String> names = new HashSet<>();
            java.util.List<ZipEntry> parts = new java.util.ArrayList<>();
            long total = 0;
            java.util.Enumeration<? extends ZipEntry> entries = zip.entries();
            while (entries.hasMoreElements()) {
                ZipEntry entry = entries.nextElement();
                String name = entry.getName();
                long bytes = entry.getSize();
                if (entry.isDirectory() || !name.matches("[A-Za-z0-9_.-]{1,160}\\.apk")
                        || !names.add(name) || bytes <= 0
                        || bytes > (name.equals("base.apk") ? MAX_BASE : MAX_SPLIT)
                        || bytes > MAX_INSTALLED_BYTES - total || entry.getCrc() < 0) {
                    return null;
                }
                total += bytes;
                parts.add(entry);
            }
            if (!names.contains("base.apk")) return null;
            File directory = Files.createTempDirectory(context.getCacheDir().toPath(), "inspect-apks-").toFile();
            java.util.List<File> staged = new java.util.ArrayList<>();
            try {
                byte[] buffer = new byte[128 * 1024];
                for (ZipEntry part : parts) {
                    File apk = new File(directory, part.getName());
                    staged.add(apk);
                    if (!extractPart(zip, part, apk, buffer)) return null;
                }
                return inspectPackage(directory, parts.size());
            } finally {
                for (File apk : staged) Files.deleteIfExists(apk.toPath());
                Files.deleteIfExists(directory.toPath());
            }
        }
    }

    private static boolean extractPart(ZipFile zip, ZipEntry part, File apk, byte[] buffer)
            throws IOException {
        CRC32 checksum = new CRC32();
        long remaining = part.getSize();
        try (InputStream in = zip.getInputStream(part);
             OutputStream out = Files.newOutputStream(apk.toPath(),
                 java.nio.file.StandardOpenOption.CREATE_NEW, java.nio.file.StandardOpenOption.WRITE)) {
            int count;
            while ((count = in.read(buffer)) != -1) {
                if (count > remaining) return false;
                remaining -= count;
                checksum.update(buffer, 0, count);
                out.write(buffer, 0, count);
            }
        }
        return remaining == 0 && checksum.getValue() == part.getCrc();
    }

    private String[] inspectPackage(File input, int parts) {
        PackageManager pm = context.getPackageManager();
        int flags = android.os.Build.VERSION.SDK_INT >= 28
                ? PackageManager.GET_SIGNING_CERTIFICATES : PackageManager.GET_SIGNATURES;
        PackageInfo signed = pm.getPackageArchiveInfo(input.getPath(), flags);
        PackageInfo info = signed != null ? signed : pm.getPackageArchiveInfo(input.getPath(), 0);
        if (info == null || !MINECRAFT.equals(info.packageName) || versionCode(info) <= 0
                || info.versionName == null || info.versionName.isEmpty()
                || info.versionName.length() > 128
                || (info.splitNames == null ? 0 : info.splitNames.length) != parts - 1) {
            return null;
        }
        return new String[] {
            info.versionName, Integer.toString(parts), fingerprint(signed),
            Long.toString(versionCode(info))
        };
    }

    private static String fingerprint(PackageInfo signed) {
        boolean modern = android.os.Build.VERSION.SDK_INT >= 28;
        android.content.pm.Signature[] signatures = !modern
            ? (signed == null ? null : signed.signatures)
            : (signed == null || signed.signingInfo == null ? null : signed.signingInfo.getApkContentsSigners());
        if (signatures != null && signatures.length > 1) return "multiple";
        String fingerprint = "";
        if (signatures != null && signatures.length == 1) {
            try {
                byte[] digest = MessageDigest.getInstance("SHA-256").digest(signatures[0].toByteArray());
                StringBuilder hex = new StringBuilder(64);
                for (byte b : digest) hex.append(Character.forDigit((b & 255) >> 4, 16))
                                         .append(Character.forDigit(b & 15, 16));
                fingerprint = hex.toString();
            } catch (NoSuchAlgorithmException impossible) {
                throw new IllegalStateException(impossible);
            }
        }
        return fingerprint;
    }
}
