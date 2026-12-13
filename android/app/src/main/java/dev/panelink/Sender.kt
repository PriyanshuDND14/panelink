package dev.panelink

import android.os.Handler
import android.os.HandlerThread
import java.io.FileOutputStream
import java.io.IOException

/** Writes frames to the accessory on one thread: they never interleave, and no caller blocks on USB. */
class Sender(private val output: FileOutputStream) {
    private val thread = HandlerThread("panelink-send").apply { start() }
    private val handler = Handler(thread.looper)

    /** For the messages that start a session; everything else is [send]. */
    fun sendClear(frame: ByteArray) {
        handler.post { write(frame) }
    }

    fun send(frame: ByteArray) {
        // Encrypted here, so records leave in the order of their nonces.
        handler.post {
            val record = try {
                Channel.seal(frame)
            } catch (e: RuntimeException) {
                return@post // queued for a session that has since ended
            }
            write(Protocol.frame(Protocol.T_SEALED, record))
        }
    }

    private fun write(frame: ByteArray) {
        try {
            output.write(frame)
        } catch (e: IOException) {
            // The reading thread sees the broken link and reports it.
        }
    }

    fun close() {
        thread.quitSafely()
    }
}
