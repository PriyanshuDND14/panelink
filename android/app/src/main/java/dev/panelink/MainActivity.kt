package dev.panelink

import android.app.Activity
import android.content.Intent
import android.hardware.usb.UsbAccessory
import android.hardware.usb.UsbManager
import android.media.MediaCodecList
import android.media.MediaFormat
import android.os.Build
import android.os.Bundle
import android.os.ParcelFileDescriptor
import android.view.Display
import android.view.Gravity
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.TextView
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Accepts the USB accessory link from the Linux daemon, shows the video it
 * sends and sends back touch and pen input.
 *
 * The protocol stays in Kotlin for now: loading the Rust `panelink-protocol`
 * crate needs a JNI library with `#[unsafe(no_mangle)]` exports, which the
 * workspace's `unsafe_code = "forbid"` blocks. Ask before changing that.
 */
class MainActivity : Activity(), SurfaceHolder.Callback {
    private lateinit var status: TextView
    private var pfd: ParcelFileDescriptor? = null

    /** The surface to decode to; a new instance each time Android recreates it. */
    private class Target(val surface: Surface)

    @Volatile private var target: Target? = null

    /** Set while video is configured; input goes nowhere otherwise. */
    @Volatile private var inputSender: Sender? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        status = TextView(this).apply {
            gravity = Gravity.CENTER
            textSize = 22f
            text = "Waiting for Panelink on your computer…\nPlug in the USB cable."
        }
        val screen = SurfaceView(this)
        screen.holder.addCallback(this)
        val input = InputCapture { inputSender?.send(frame(T_INPUT, it)) }
        screen.setOnTouchListener(input)
        screen.setOnHoverListener(input)
        screen.setOnGenericMotionListener(input)
        setContentView(FrameLayout(this).apply {
            addView(screen)
            addView(status)
        })
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.attributes = window.attributes.apply {
            preferredDisplayModeId = fastestMode()?.modeId ?: 0
            layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
        }
        window.insetsController?.apply {
            systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            hide(WindowInsets.Type.systemBars())
        }
        handle(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent)
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        target = Target(holder.surface)
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {}

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        target = null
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
        Thread({ serve(fd) }, "panelink-usb").start()
    }

    private fun show(text: String) = runOnUiThread {
        status.text = text
        status.visibility = View.VISIBLE
    }

    private fun serve(fd: ParcelFileDescriptor) {
        val input = UsbInput(FileInputStream(fd.fileDescriptor))
        val sender = Sender(FileOutputStream(fd.fileDescriptor))
        var video: Video? = null
        fun stopVideo() {
            if (inputSender === sender) inputSender = null
            video?.close()
            video = null
        }
        show("Connected to computer")
        try {
            val header = ByteArray(HEADER_LEN)
            var payload = ByteArray(64 * 1024)
            while (true) {
                input.readFully(header, HEADER_LEN)
                val h = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN)
                if (header[0] != 'P'.code.toByte() || header[1] != 'L'.code.toByte()) throw IOException("bad magic")
                if (header[2].toInt() != VERSION) throw IOException("unsupported version")
                val type = header[3].toInt() and 0xFF
                val len = h.getInt(4)
                if (len < 0 || len > MAX_PAYLOAD) throw IOException("payload too large")
                if (len > payload.size) payload = ByteArray(maxOf(len, minOf(payload.size * 2, MAX_PAYLOAD)))
                input.readFully(payload, len)
                when (type) {
                    T_HELLO -> {
                        val n = if (len > 0) payload[0].toInt() and 0xFF else throw IOException("truncated")
                        if (n > 64 || n + 1 != len) throw IOException("bad hello")
                        stopVideo()
                        show("Connected to ${String(payload, 1, n, Charsets.UTF_8)}")
                        sender.send(hello(Build.MODEL))
                        sender.send(deviceInfo())
                    }
                    T_DISPLAY_CONFIG -> {
                        stopVideo()
                        video = displayConfig(payload, len)
                        inputSender = sender
                    }
                    T_VIDEO_FRAME -> {
                        // u64 pts, u8 keyframe, then the access unit.
                        if (len < 9 || payload[8] !in 0..1) throw IOException("bad video frame")
                        val pts = ByteBuffer.wrap(payload, 0, 8).order(ByteOrder.LITTLE_ENDIAN).long
                        val current = video ?: throw IOException("video before its configuration")
                        if (current.frame(payload, 9, len - 9, pts, payload[8] == 1.toByte())) {
                            sender.send(frame(T_REQUEST_KEYFRAME, ByteArray(0)))
                        }
                    }
                    T_PING -> {
                        if (len != 8) throw IOException("bad ping")
                        sender.send(frame(T_PONG, payload.copyOf(len)))
                    }
                    // Keep reading: the next Hello may come over the same link.
                    T_BYE -> {
                        stopVideo()
                        show("Computer disconnected")
                    }
                    else -> { /* later steps */ }
                }
            }
        } catch (e: IOException) {
            show("Disconnected: ${e.message}")
        } catch (e: IllegalArgumentException) {
            show("Video decoder rejected the stream: ${e.message}")
        } catch (e: IllegalStateException) {
            show("Video decoder failed: ${e.message}")
        } finally {
            stopVideo()
            sender.close()
            fd.close()
        }
    }

    private fun displayConfig(payload: ByteArray, len: Int): Video {
        if (len != 13) throw IOException("bad display config")
        val p = ByteBuffer.wrap(payload, 0, len).order(ByteOrder.LITTLE_ENDIAN)
        val width = p.int
        val height = p.int
        val refreshMhz = p.int
        val codec = p.get().toInt()
        if (width !in 320..7680 || height !in 240..4320 || refreshMhz !in 1000..240_000) {
            throw IOException("display mode out of range")
        }
        if (codec != CODEC_H264) throw IOException("unsupported codec")
        return Video(width, height, refreshMhz / 1000)
    }

    /**
     * The video of one DisplayConfig. The decoder is created once there is a
     * surface, and recreated when the surface changes or the decoder fails.
     */
    private inner class Video(private val width: Int, private val height: Int, private val fps: Int) {
        private var decoder: VideoDecoder? = null
        private var decoderTarget: Target? = null
        private var failures = 0
        private var needKeyframe = true

        /** Decode or drop one frame. True if the computer must send a keyframe. */
        fun frame(data: ByteArray, offset: Int, length: Int, ptsUs: Long, keyframe: Boolean): Boolean {
            decoder?.let {
                if (it.rendered) failures = 0
                if (it.failed) failures++
                if (it.failed || decoderTarget !== target) close()
            }
            var request = false
            val current = decoder ?: run {
                val to = target ?: return false
                if (failures > 2) throw IOException("the video decoder keeps failing")
                needKeyframe = true
                request = !keyframe
                VideoDecoder(to.surface, width, height, fps) { runOnUiThread { status.visibility = View.GONE } }
                    .also {
                        decoder = it
                        decoderTarget = to
                    }
            }
            if (needKeyframe && !keyframe) return request
            needKeyframe = false
            current.decode(data, offset, length, ptsUs, keyframe)
            return false
        }

        fun close() {
            decoder?.release()
            decoder = null
        }
    }

    /**
     * The accessory driver discards whatever part of a USB packet a read has
     * no room for, so always read into a large buffer.
     */
    private class UsbInput(private val stream: FileInputStream) {
        private val chunk = ByteArray(16 * 1024)
        private var start = 0
        private var end = 0

        fun readFully(into: ByteArray, length: Int) {
            var off = 0
            while (off < length) {
                if (start == end) {
                    val n = stream.read(chunk)
                    if (n < 0) throw IOException("link closed")
                    start = 0
                    end = n
                }
                val n = minOf(end - start, length - off)
                System.arraycopy(chunk, start, into, off, n)
                start += n
                off += n
            }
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

    /** The mode with the highest refresh rate at the current resolution. */
    private fun fastestMode(): Display.Mode? {
        val display = display ?: return null
        val now = display.mode
        return display.supportedModes
            .filter { it.physicalWidth == now.physicalWidth && it.physicalHeight == now.physicalHeight }
            .maxByOrNull { it.refreshRate }
    }

    private fun deviceInfo(): ByteArray {
        val metrics = resources.displayMetrics
        val mode = fastestMode()
        val a = mode?.physicalWidth ?: metrics.widthPixels
        val b = mode?.physicalHeight ?: metrics.heightPixels
        val width = maxOf(a, b)
        val height = minOf(a, b)
        val codecs = MediaCodecList(MediaCodecList.REGULAR_CODECS)
        fun decodes(mime: String) =
            codecs.findDecoderForFormat(MediaFormat.createVideoFormat(mime, width, height)) != null
        var decoders = 0
        if (decodes(MediaFormat.MIMETYPE_VIDEO_AVC)) decoders = decoders or (1 shl CODEC_H264)
        if (decodes(MediaFormat.MIMETYPE_VIDEO_HEVC)) decoders = decoders or (1 shl CODEC_HEVC)
        val p = ByteBuffer.allocate(17).order(ByteOrder.LITTLE_ENDIAN)
            .putInt(width)
            .putInt(height)
            .putInt(((mode?.refreshRate ?: 60f) * 1000).toInt())
            .putShort(metrics.densityDpi.toShort())
            .put(10) // max touch points; the daemon does not use it yet
            .put(0) // has a stylus; the daemon does not use it yet
            .put(decoders.toByte())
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
        const val T_DISPLAY_CONFIG = 3
        const val T_VIDEO_FRAME = 4
        const val T_REQUEST_KEYFRAME = 5
        const val T_INPUT = 6
        const val T_PING = 7
        const val T_PONG = 8
        const val T_BYE = 9
        const val CODEC_H264 = 0
        const val CODEC_HEVC = 1
    }
}
