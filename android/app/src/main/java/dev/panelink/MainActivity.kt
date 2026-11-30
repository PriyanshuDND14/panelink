package dev.panelink

import android.app.Activity
import android.content.Intent
import android.hardware.usb.UsbAccessory
import android.hardware.usb.UsbManager
import android.os.Build
import android.os.Bundle
import android.os.ParcelFileDescriptor
import android.view.Gravity
import android.widget.TextView
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Step 1 test app: accepts the USB accessory link from the Linux daemon and
 * answers Hello / Ping so `panelinkd link-test` can verify the connection.
 *
 * The tiny message codec below covers only the step 1 messages. In step 2 it
 * is replaced by the shared Rust `panelink-protocol` crate loaded through the
 * NDK, so both ends run the same, tested decoder.
 */
class MainActivity : Activity() {
    private lateinit var status: TextView
    private var pfd: ParcelFileDescriptor? = null
    private var worker: Thread? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        status = TextView(this).apply {
            gravity = Gravity.CENTER
            textSize = 22f
            text = "Waiting for Panelink on your computer…\nPlug in the USB cable."
        }
        setContentView(status)
        handle(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent)
    }

    private fun handle(intent: Intent?) {
        if (intent?.action != UsbManager.ACTION_USB_ACCESSORY_ATTACHED) return
        val accessory: UsbAccessory = intent.getParcelableExtra(
            UsbManager.EXTRA_ACCESSORY, UsbAccessory::class.java
        ) ?: return
        // Launching from the accessory intent means the user already granted
        // permission in the system prompt. Double-check the identity anyway.
        if (accessory.manufacturer != "Panelink" || accessory.model != "Panelink Display") return
        val usb = getSystemService(UsbManager::class.java)
        if (!usb.hasPermission(accessory)) return
        val fd = usb.openAccessory(accessory) ?: return
        pfd?.close()
        pfd = fd
        worker = Thread({ serve(fd) }, "panelink-usb").also { it.start() }
    }

    private fun show(text: String) = runOnUiThread { status.text = text }

    private fun serve(fd: ParcelFileDescriptor) {
        val input = FileInputStream(fd.fileDescriptor)
        val output = FileOutputStream(fd.fileDescriptor)
        show("Connected to computer")
        try {
            val header = ByteArray(HEADER_LEN)
            while (true) {
                readFully(input, header)
                val h = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN)
                if (header[0] != 'P'.code.toByte() || header[1] != 'L'.code.toByte()) throw IOException("bad magic")
                if (header[2].toInt() != VERSION) throw IOException("unsupported version")
                val type = header[3].toInt() and 0xFF
                val len = h.getInt(4)
                if (len < 0 || len > MAX_PAYLOAD) throw IOException("payload too large")
                val payload = ByteArray(len)
                readFully(input, payload)
                when (type) {
                    T_HELLO -> {
                        val n = payload.getOrNull(0)?.toInt()?.and(0xFF) ?: throw IOException("truncated")
                        if (n > 64 || n + 1 != len) throw IOException("bad hello")
                        val host = String(payload, 1, n, Charsets.UTF_8)
                        show("Connected to $host")
                        output.write(hello(Build.MODEL))
                        output.write(deviceInfo())
                    }
                    T_PING -> {
                        if (len != 8) throw IOException("bad ping")
                        output.write(frame(T_PONG, payload))
                    }
                    T_BYE -> { show("Computer disconnected"); return }
                    else -> { /* later steps */ }
                }
            }
        } catch (e: IOException) {
            show("Disconnected: ${e.message}")
        } finally {
            fd.close()
        }
    }

    private fun readFully(input: FileInputStream, buf: ByteArray) {
        var off = 0
        while (off < buf.size) {
            val n = input.read(buf, off, buf.size - off)
            if (n < 0) throw IOException("link closed")
            off += n
        }
    }

    private fun frame(type: Int, payload: ByteArray): ByteArray =
        ByteBuffer.allocate(HEADER_LEN + payload.size).order(ByteOrder.LITTLE_ENDIAN)
            .put('P'.code.toByte()).put('L'.code.toByte()).put(VERSION.toByte()).put(type.toByte())
            .putInt(payload.size).put(payload).array()

    private fun hello(name: String): ByteArray {
        var bytes = name.toByteArray(Charsets.UTF_8)
        if (bytes.size > 64) bytes = bytes.copyOf(64) // daemon validates UTF-8; model names are ASCII
        return frame(T_HELLO, byteArrayOf(bytes.size.toByte()) + bytes)
    }

    private fun deviceInfo(): ByteArray {
        val metrics = resources.displayMetrics
        val mode = display?.mode
        val refreshMhz = ((mode?.refreshRate ?: 60f) * 1000).toInt()
        val p = ByteBuffer.allocate(17).order(ByteOrder.LITTLE_ENDIAN)
            .putInt(mode?.physicalWidth ?: metrics.widthPixels)
            .putInt(mode?.physicalHeight ?: metrics.heightPixels)
            .putInt(refreshMhz)
            .putShort(metrics.densityDpi.toShort())
            .put(10) // max touch points; queried properly in step 3
            .put(0) // stylus support is detected from InputDevice in step 3
            .put(0b011) // H.264 + HEVC; queried from MediaCodecList in step 2
        return frame(T_DEVICE_INFO, p.array())
    }

    override fun onDestroy() {
        pfd?.close()
        super.onDestroy()
    }

    companion object {
        const val HEADER_LEN = 8
        const val VERSION = 1
        const val MAX_PAYLOAD = 8 * 1024 * 1024
        const val T_HELLO = 1
        const val T_DEVICE_INFO = 2
        const val T_PING = 7
        const val T_PONG = 8
        const val T_BYE = 9
    }
}
