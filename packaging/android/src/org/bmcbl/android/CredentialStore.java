package org.bmcbl.android;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.util.Arrays;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/** Encrypts account records with a non-exportable Android Keystore key. */
final class CredentialStore {
    private static final String KEY_ALIAS = "bmcbl.bedrock-auth.aes256.v1";
    private static final int IV_BYTES = 12;
    private static final int MAX_SECRET_BYTES = 1024 * 1024;
    private final SharedPreferences records;

    CredentialStore(Context context) {
        records = context.getSharedPreferences("bmcbl_bedrock_auth_v1", Context.MODE_PRIVATE);
    }

    private SecretKey key(boolean create) throws Exception {
        KeyStore keystore = KeyStore.getInstance("AndroidKeyStore");
        keystore.load(null);
        if (keystore.containsAlias(KEY_ALIAS)) {
            return (SecretKey) keystore.getKey(KEY_ALIAS, null);
        }
        if (!create || !records.getAll().isEmpty()) {
            throw new java.security.KeyStoreException("Credential encryption key unavailable");
        }
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(KEY_ALIAS,
            KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setRandomizedEncryptionRequired(true)
            .setKeySize(256)
            .build());
        return generator.generateKey();
    }

    public synchronized byte[] read(String name) throws Exception {
        String encoded = records.getString(name, null);
        if (encoded == null) return null;
        byte[] record = Base64.decode(encoded, Base64.NO_WRAP);
        if (record.length < IV_BYTES + 16 || record.length > MAX_SECRET_BYTES + IV_BYTES + 16) {
            throw new java.io.IOException("Invalid encrypted credential length");
        }
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.DECRYPT_MODE, key(false), new GCMParameterSpec(128, record, 0, IV_BYTES));
        cipher.updateAAD(name.getBytes(StandardCharsets.UTF_8));
        return cipher.doFinal(record, IV_BYTES, record.length - IV_BYTES);
    }

    public synchronized void write(String name, byte[] secret) throws Exception {
        try {
            if (secret.length > MAX_SECRET_BYTES) throw new java.io.IOException("Credential too large");
            Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.ENCRYPT_MODE, key(true));
            cipher.updateAAD(name.getBytes(StandardCharsets.UTF_8));
            byte[] iv = cipher.getIV();
            if (iv.length != IV_BYTES) throw new java.io.IOException("Unexpected GCM IV size");
            byte[] encrypted = cipher.doFinal(secret);
            byte[] record = Arrays.copyOf(iv, iv.length + encrypted.length);
            System.arraycopy(encrypted, 0, record, iv.length, encrypted.length);
            if (!records.edit().putString(name, Base64.encodeToString(record, Base64.NO_WRAP)).commit()) {
                throw new java.io.IOException("Credential write failed");
            }
        } finally {
            Arrays.fill(secret, (byte) 0);
        }
    }

    public synchronized void delete(String name) throws Exception {
        if (!records.edit().remove(name).commit()) throw new java.io.IOException("Credential delete failed");
    }
}
