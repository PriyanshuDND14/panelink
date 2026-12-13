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
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.Button
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import dev.panelink.Protocol.CODEC_H264
import dev.panelink.Protocol.CODEC_HEVC
import dev.panelink.Protocol.MAX_SEALED
import dev.panelink.Protocol.T_BYE
import dev.panelink.Protocol.T_DEVICE_INFO
import dev.panelink.Protocol.T_DISPLAY_CONFIG
import dev.panelink.Protocol.T_HANDSHAKE
import dev.panelink.Protocol.T_HELLO
import dev.panelink.Protocol.T_INPUT
import dev.panelink.Protocol.T_PAIRING
import dev.panelink.Protocol.T_PING
import dev.panelink.Protocol.T_PONG
import dev.panelink.Protocol.T_REQUEST_KEYFRAME
import dev.panelink.Protocol.T_SEALED
import dev.panelink.Protocol.T_VIDEO_FRAME
import dev.panelink.Protocol.frame
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Accepts the USB accessory link from the Linux daemon, shows the video it
 * sends and sends back touch and pen input. Everything after the handshake is
 * encrypted, and nothing is shown or sent until the computer is paired: the
 * user has to accept the pairing code here as well as on the computer.
 */
class MainActivity : Activity(), SurfaceHolder.Callback {
    private lateinit var status: TextView
    private lateinit var codesMatch: Button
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
        codesMatch = Button(this).apply {
            text = "Codes match"
            textSize = 22f
            visibility = View.GONE
        }
        val screen = SurfaceView(this)
        screen.holder.addCallback(this)
        val input = InputCapture { inputSender?.send(frame(T_INPUT, it)) }
        screen.setOnTouchListener(input)
        screen.setOnHoverListener(input)
        screen.setOnGenericMotionListener(input)
        setContentView(FrameLayout(this).apply {
            addView(screen)
            // Not clickable itself, so touches beside the button reach the screen.
            addView(LinearLayout(context).apply {
                orientation = LinearLayout.VERTICAL
                gravity = Gravity.CENTER
                addView(status)
                addView(codesMatch, LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT))
            })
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

    /** Show a message, with the "Codes match" button if there is something to accept. */
    private fun show(text: String, onAccept: (() -> Unit)? = null) = runOnUiThread {
        status.text = text
        status.visibility = View.VISIBLE
        codesMatch.visibility = if (onAccept == null) View.GONE else View.VISIBLE
        codesMatch.setOnClickListener { onAccept?.invoke() }
    }

    private fun serve(fd: ParcelFileDescriptor) {
        val usb = FileInputStream(fd.fileDescriptor)
        val sender = Sender(FileOutputStream(fd.fileDescriptor))
        val session = Session(sender)
        show("Connected to computer")
        try {
            // The accessory driver discards whatever part of a USB packet a
            // read has no room for, so always read into a large buffer.
            val chunk = ByteArray(16 * 1024)
            val frames = FrameReader(session::clear)
            while (true) {
                val n = usb.read(chunk)
                if (n < 0) throw IOException("link closed")
                frames.push(chunk, n)
            }
        } catch (e: IOException) {
            show("Disconnected: ${e.message}")
        } catch (e: IllegalArgumentException) {
            show("Video decoder rejected the stream: ${e.message}")
        } catch (e: IllegalStateException) {
            show("Video decoder failed: ${e.message}")
        } catch (e: RuntimeException) {
            show("Connection refused: ${e.message}")
        } finally {
            session.stopVideo()
            sender.close()
            fd.close()
        }
    }

    /**
     * One link's handshake, pairing and messages. All on the reading thread,
     * except [accept], so the pairing state is only changed under the lock.
     */
    private inner class Session(private val sender: Sender) {
        private val identity = Identity(this@MainActivity)
        private var computer = ""
        private var peer: ByteArray? = null
        private var code = 0
        /** Whether this device accepts the computer's key: known, or confirmed here. */
        private var accepted = false
        private var computerAccepts = false
        @Volatile private var paired = false
        private var video: Video? = null
        private var record = ByteArray(0)
        private var inner = FrameReader(::sealed)
        private val plain = ByteArray(MAX_SEALED)

        fun stopVideo() {
            if (inputSender === sender) inputSender = null
            video?.close()
            video = null
        }

        /** A frame as it arrived: only what starts or carries a session. */
        fun clear(type: Int, payload: ByteArray, len: Int) {
            when (type) {
                T_HELLO -> {
                    computer = name(payload, len)
                    stopVideo()
                    synchronized(this) {
                        peer = null
                        computerAccepts = false
                        paired = false
                    }
                    inner = FrameReader(::sealed)
                    Channel.respond(identity.keys())
                    show("Connecting to $computer…")
                }
                T_HANDSHAKE -> {
                    Channel.handshake(payload, len)?.let { sender.sendClear(frame(T_HANDSHAKE, it)) }
                    val done = Channel.finish() ?: return
                    val key = done.copyOf(KEY_LEN)
                    synchronized(this) {
                        peer = key
                        code = ByteBuffer.wrap(done, KEY_LEN, 4).order(ByteOrder.LITTLE_ENDIAN).int
                        accepted = identity.knows(key)
                        sendAccepted()
                    }
                }
                T_SEALED -> {
                    if (peer == null) throw IOException("encrypted data before the handshake")
                    // Channel.open copies exactly len bytes, so the buffer may be longer.
                    if (record.size < len) record = ByteArray(MAX_SEALED)
                    System.arraycopy(payload, 0, record, 0, len)
                    inner.push(plain, Channel.open(record, len, plain))
                }
                else -> throw IOException("unencrypted message")
            }
        }

        /** A frame from inside the encrypted records. */
        private fun sealed(type: Int, payload: ByteArray, len: Int) {
            when (type) {
                T_PAIRING -> pairing(payload, len)
                // Keep reading: the next Hello may come over the same link.
                T_BYE -> {
                    stopVideo()
                    show("Computer disconnected")
                }
                else -> {
                    if (!paired) throw IOException("the computer is not paired")
                    message(type, payload, len)
                }
            }
        }

        @Synchronized
        private fun pairing(payload: ByteArray, len: Int) {
            val key = peer
            if (len != 1 || payload[0] !in 0..1 || key == null) throw IOException("bad pairing message")
            computerAccepts = payload[0] == 1.toByte()
            advance(key)
        }

        /** The user pressed "Codes match" for the computer with this key. */
        @Synchronized
        private fun accept(key: ByteArray) {
            // A new session may have started since the button was shown.
            if (peer !== key) return
            accepted = true
            sendAccepted()
            advance(key)
        }

        private fun sendAccepted() {
            sender.send(frame(T_PAIRING, byteArrayOf(if (accepted) 1 else 0)))
        }

        /** Pair once both ends accept; until then show the code. */
        private fun advance(key: ByteArray) {
            if (paired) return
            if (accepted && computerAccepts) {
                identity.remember(key)
                paired = true
                show("Connected to $computer")
                sender.send(hello(Build.MODEL))
                sender.send(deviceInfo())
                return
            }
            val shown = "Pairing code\n%03d %03d\n\n".format(code / 1000, code % 1000)
            if (accepted) {
                show(shown + "Confirm on $computer only if it shows the same code.")
            } else {
                show(shown + "Press the button, here and on $computer, only if both show this code.") {
                    accept(key)
                }
            }
        }

        private fun message(type: Int, payload: ByteArray, len: Int) {
            when (type) {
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
                else -> { /* nothing else comes from the computer */ }
            }
        }

        private fun name(payload: ByteArray, len: Int): String {
            val n = if (len > 0) payload[0].toInt() and 0xFF else throw IOException("truncated")
            if (n > 64 || n + 1 != len) throw IOException("bad hello")
            return String(payload, 1, n, Charsets.UTF_8)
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

    private companion object {
        const val KEY_LEN = 32
    }
}
