package com.estrogencat.sunbird;

import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.util.Arrays;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/** Encrypts with a key that never leaves Android's keystore. Sunbird calls it. */
final class Vault {
   private static final String STORE = "AndroidKeyStore";
   private static final String NAME = "sunbird-logins";
   private static final int IV = 12;

   private Vault() {}

   private static SecretKey key() throws Exception {
      KeyStore store = KeyStore.getInstance(STORE);
      store.load(null);
      SecretKey known = (SecretKey) store.getKey(NAME, null);
      if (known != null) {
         return known;
      }
      KeyGenerator maker = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE);
      maker.init(
         new KeyGenParameterSpec.Builder(NAME, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build());
      return maker.generateKey();
   }

   private static Cipher cipher() throws GeneralSecurityException {
      return Cipher.getInstance("AES/GCM/NoPadding");
   }

   static byte[] seal(byte[] plain) throws Exception {
      Cipher cipher = cipher();
      cipher.init(Cipher.ENCRYPT_MODE, key());
      byte[] iv = cipher.getIV();
      byte[] sealed = cipher.doFinal(plain);
      byte[] all = Arrays.copyOf(iv, IV + sealed.length);
      System.arraycopy(sealed, 0, all, IV, sealed.length);
      return all;
   }

   static byte[] open(byte[] all) throws Exception {
      Cipher cipher = cipher();
      cipher.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(128, all, 0, IV));
      return cipher.doFinal(all, IV, all.length - IV);
   }
}
