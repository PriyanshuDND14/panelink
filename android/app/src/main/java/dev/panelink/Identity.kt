package dev.panelink

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.io.File
import java.security.KeyStore
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * This device's key pair and the computers it has paired with. The key pair is
 * stored encrypted with a key that never leaves the Android Keystore.
 */
class Identity(context: Context) {
    private val file = File(context.filesDir, "identity")
    private val peers = context.getSharedPreferences("peers", Context.MODE_PRIVATE)

    /** Created on first use, or again if the stored one can no longer be read. */
    fun keys(): ByteArray {
        if (file.exists()) {
            try {
                val stored = file.readBytes()
                val cipher = Cipher.getInstance(CIPHER)
                cipher.init(Cipher.DECRYPT_MODE, wrapper(), GCMParameterSpec(128, stored, 0, IV_LEN))
                return cipher.doFinal(stored, IV_LEN, stored.size - IV_LEN)
            } catch (e: java.security.GeneralSecurityException) {
                // The computer will not recognise a new key, so it asks to pair again.
                peers.edit().clear().apply()
            } catch (e: IllegalArgumentException) {
                peers.edit().clear().apply()
            }
        }
        val keys = Channel.keypair()
        val cipher = Cipher.getInstance(CIPHER)
        cipher.init(Cipher.ENCRYPT_MODE, wrapper())
        file.writeBytes(cipher.iv + cipher.doFinal(keys))
        return keys
    }

    fun knows(peer: ByteArray): Boolean = peers.contains(Base64.getEncoder().encodeToString(peer))

    fun remember(peer: ByteArray) {
        peers.edit().putBoolean(Base64.getEncoder().encodeToString(peer), true).apply()
    }

    private fun wrapper(): SecretKey {
        val store = KeyStore.getInstance(PROVIDER).apply { load(null) }
        (store.getKey(ALIAS, null) as SecretKey?)?.let { return it }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER)
        generator.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build()
        )
        return generator.generateKey()
    }

    private companion object {
        const val PROVIDER = "AndroidKeyStore"
        const val ALIAS = "panelink-identity"
        const val CIPHER = "AES/GCM/NoPadding"
        const val IV_LEN = 12
    }
}
