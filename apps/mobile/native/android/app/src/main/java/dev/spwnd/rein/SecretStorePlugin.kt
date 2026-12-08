package dev.spwnd.rein

import android.app.Activity
import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.security.KeyStore
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

@InvokeArg
internal class SecretGetArgs {
  lateinit var key: String
}

@InvokeArg
internal class SecretSetArgs {
  lateinit var key: String
  lateinit var value: String
}

@InvokeArg
internal class SecretDeleteArgs {
  lateinit var key: String
}

/**
 * Small Android Keystore-backed secret store (ADR-016).
 *
 * A single AES-256/GCM master key lives in the Android Keystore (hardware
 * backed where the device offers it) and never leaves it. Each value is
 * encrypted with a fresh IV, bound to its logical key as AAD, and the
 * ciphertext lives in private SharedPreferences. The daemon pairing token is
 * the only caller today; the Rust commands are `secret_get`, `secret_set` and
 * `secret_delete`.
 *
 * This is deliberately not a general purpose credential vault: there is no
 * biometric gate yet (Android Keystore-backed is the Phase 3 requirement) and
 * values are capped by the caller in Rust.
 *
 * Durability (ADR-100): the app's device key and rein-connect session live
 * here, and losing either signs the phone out, or makes it a new device. So
 * a write is committed to disk before it resolves (`commit`, not `apply`,
 * which a killed process can lose), and a read deletes an entry only when it
 * can never be decrypted (another master key's ciphertext, or a damaged
 * record). A Keystore that fails for any other reason (busy, not ready yet)
 * rejects the read and keeps the entry for the next one.
 */
@TauriPlugin
class SecretStorePlugin(private val activity: Activity) : Plugin(activity) {
  private companion object {
    const val ANDROID_KEYSTORE = "AndroidKeyStore"
    const val KEY_ALIAS = "rein.secret-store.v1"
    const val PREFERENCES = "rein_secrets"
    const val TRANSFORMATION = "AES/GCM/NoPadding"
    const val GCM_TAG_BITS = 128
    const val IV_BYTES = 12
  }

  private val preferences by lazy {
    activity.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)
  }

  private val keyStore by lazy {
    KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
  }

  /** The master key, or null when none was ever made on this install. */
  private fun existingKey(): SecretKey? = keyStore.getKey(KEY_ALIAS, null) as? SecretKey

  /**
   * The master key, made on first use. Synchronized so two first writes
   * cannot each make one, leaving the first value under a key that is gone.
   */
  @Synchronized
  private fun masterKey(): SecretKey {
    val existing = existingKey()
    if (existing != null) return existing

    val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
    generator.init(
      KeyGenParameterSpec.Builder(
        KEY_ALIAS,
        KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
      )
        .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
        .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
        .setKeySize(256)
        .setUserAuthenticationRequired(false)
        .build(),
    )
    return generator.generateKey()
  }

  @Command
  fun secretGet(invoke: Invoke) {
    val args = invoke.parseArgs(SecretGetArgs::class.java)
    val stored = preferences.getString(args.key, null)
    if (stored == null) {
      val result = JSObject()
      result.put("value", null)
      invoke.resolve(result)
      return
    }

    val parts = stored.split(":", limit = 2)
    val (iv, ciphertext) =
      try {
        require(parts.size == 2) { "stored secret is malformed" }
        Pair(Base64.decode(parts[0], Base64.NO_WRAP), Base64.decode(parts[1], Base64.NO_WRAP))
      } catch (error: IllegalArgumentException) {
        // A damaged record can never be read: drop it so the app starts over.
        dropUnreadable(args.key)
        invoke.reject("could not read the stored secret: ${error.message}")
        return
      }

    try {
      // No master key while a record exists means the key is gone for good
      // (the Keystore was reset); making a new one would not read it either.
      val key = existingKey()
      if (key == null) {
        dropUnreadable(args.key)
        invoke.reject("could not read the stored secret: its key is gone")
        return
      }
      val cipher = Cipher.getInstance(TRANSFORMATION)
      cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(GCM_TAG_BITS, iv))
      cipher.updateAAD(args.key.toByteArray(Charsets.UTF_8))
      val clear = cipher.doFinal(ciphertext).toString(Charsets.UTF_8)
      val result = JSObject()
      result.put("value", clear)
      invoke.resolve(result)
    } catch (error: AEADBadTagException) {
      // Sealed under another master key: it can never be decrypted.
      dropUnreadable(args.key)
      invoke.reject("could not read the stored secret: ${error.message}")
    } catch (error: Exception) {
      // Anything else (a busy or not-yet-ready Keystore) may pass: keep the
      // entry, or a hiccup at start would cost the phone its device key and
      // its session.
      invoke.reject("could not read the stored secret right now: ${error.message}")
    }
  }

  private fun dropUnreadable(key: String) {
    preferences.edit().remove(key).commit()
  }

  @Command
  fun secretSet(invoke: Invoke) {
    val args = invoke.parseArgs(SecretSetArgs::class.java)
    try {
      val cipher = Cipher.getInstance(TRANSFORMATION)
      cipher.init(Cipher.ENCRYPT_MODE, masterKey())
      cipher.updateAAD(args.key.toByteArray(Charsets.UTF_8))
      val ciphertext = cipher.doFinal(args.value.toByteArray(Charsets.UTF_8))
      val encoded =
        Base64.encodeToString(cipher.iv, Base64.NO_WRAP) +
          ":" +
          Base64.encodeToString(ciphertext, Base64.NO_WRAP)
      // Committed before the caller hears it is stored: `apply` writes later,
      // and a process killed before then loses the write.
      if (!preferences.edit().putString(args.key, encoded).commit()) {
        invoke.reject("could not store the secret: the write did not reach the disk")
        return
      }
      invoke.resolve()
    } catch (error: Exception) {
      invoke.reject("could not store the secret: ${error.message}")
    }
  }

  @Command
  fun secretDelete(invoke: Invoke) {
    val args = invoke.parseArgs(SecretDeleteArgs::class.java)
    if (!preferences.edit().remove(args.key).commit()) {
      invoke.reject("could not delete the secret: the write did not reach the disk")
      return
    }
    invoke.resolve()
  }
}
