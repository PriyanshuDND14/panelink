package dev.panelink

import android.os.Handler
import android.os.HandlerThread
import java.io.FileOutputStream
import java.io.IOException

/** Writes frames to the accessory on one thread: they never interleave, and no caller blocks on USB. */
class Sender(private val output: FileOutputStream) {
    private val thread = HandlerThread("panelink-send").apply { start() }
    private val handler = Handler(thread.looper)

    fun send(frame: ByteArray) {
        handler.post {
            try {
                output.write(frame)
            } catch (e: IOException) {
                // The reading thread sees the broken link and reports it.
            }
        }
    }

    fun close() {
        thread.quitSafely()
    }
}
