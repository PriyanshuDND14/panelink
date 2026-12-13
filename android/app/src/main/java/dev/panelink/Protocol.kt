package dev.panelink

import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder

/** The frame format of `crates/protocol`. */
object Protocol {
    const val HEADER_LEN = 8
    const val VERSION = 3
    const val MAX_PAYLOAD = 8 * 1024 * 1024
    const val MAX_SEALED = 65535
    const val T_HELLO = 1
    const val T_DEVICE_INFO = 2
    const val T_DISPLAY_CONFIG = 3
    const val T_VIDEO_FRAME = 4
    const val T_REQUEST_KEYFRAME = 5
    const val T_INPUT = 6
    const val T_PING = 7
    const val T_PONG = 8
    const val T_BYE = 9
    const val T_HANDSHAKE = 10
    const val T_SEALED = 11
    const val T_PAIRING = 12
    const val T_PAUSE = 13
    const val CODEC_H264 = 0
    const val CODEC_HEVC = 1

    fun frame(type: Int, payload: ByteArray): ByteArray =
        ByteBuffer.allocate(HEADER_LEN + payload.size).order(ByteOrder.LITTLE_ENDIAN)
            .put('P'.code.toByte()).put('L'.code.toByte()).put(VERSION.toByte()).put(type.toByte())
            .putInt(payload.size).put(payload).array()
}

/**
 * Cuts a byte stream into frames. [onFrame] gets a payload buffer that is only
 * valid during the call and is reused for the next frame.
 */
class FrameReader(private val onFrame: (type: Int, payload: ByteArray, length: Int) -> Unit) {
    private val header = ByteArray(Protocol.HEADER_LEN)
    private var payload = ByteArray(64 * 1024)
    private var filled = 0
    /** Payload length, or -1 while still reading the header. */
    private var length = -1

    fun push(data: ByteArray, count: Int) {
        var off = 0
        while (off < count) {
            val into = if (length < 0) header else payload
            val want = if (length < 0) Protocol.HEADER_LEN else length
            val n = minOf(count - off, want - filled)
            System.arraycopy(data, off, into, filled, n)
            off += n
            filled += n
            if (length < 0 && filled == Protocol.HEADER_LEN) readHeader()
            if (length >= 0 && filled == length) {
                val len = length
                length = -1
                filled = 0
                onFrame(header[3].toInt() and 0xFF, payload, len)
            }
        }
    }

    private fun readHeader() {
        if (header[0] != 'P'.code.toByte() || header[1] != 'L'.code.toByte()) throw IOException("bad magic")
        if (header[2].toInt() != Protocol.VERSION) {
            throw IOException(
                "the computer speaks protocol version ${header[2]}, not ${Protocol.VERSION}. " +
                    "Update Panelink on the computer and this device."
            )
        }
        val type = header[3].toInt() and 0xFF
        val len = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN).getInt(4)
        val sealed = type == Protocol.T_SEALED || type == Protocol.T_HANDSHAKE
        if (len < 0 || len > if (sealed) Protocol.MAX_SEALED else Protocol.MAX_PAYLOAD) {
            throw IOException("payload too large")
        }
        if (len > payload.size) {
            payload = ByteArray(maxOf(len, minOf(payload.size * 2, Protocol.MAX_PAYLOAD)))
        }
        length = len
        filled = 0
    }
}
