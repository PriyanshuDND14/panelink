package dev.panelink

/**
 * The Rust `panelink-channel` crate, through `crates/jni`. There is one session
 * at a time. Every function throws [RuntimeException] when it refuses.
 */
object Channel {
    init {
        System.loadLibrary("panelink")
    }

    /** A new private key followed by its public key, 32 bytes each. */
    external fun keypair(): ByteArray

    /** Drop any session and wait for the computer's handshake. */
    external fun respond(keys: ByteArray)

    /** Process a handshake message; the reply to send, if any. */
    external fun handshake(message: ByteArray, length: Int): ByteArray?

    /** Once the handshake is complete: the peer's key, then the pairing code. */
    external fun finish(): ByteArray?

    external fun seal(plaintext: ByteArray): ByteArray

    /** Decrypt into [out], which must be at least [length] long. */
    external fun open(record: ByteArray, length: Int, out: ByteArray): Int
}
