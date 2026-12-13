package dev.panelink

import android.media.MediaCodec
import android.media.MediaCodecInfo.CodecCapabilities
import android.media.MediaFormat
import android.os.Handler
import android.os.HandlerThread
import android.view.Surface
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

/** A low-latency H.264 decoder that shows each frame on [surface] as soon as it is decoded. */
class VideoDecoder(surface: Surface, width: Int, height: Int, fps: Int, onFirstFrame: () -> Unit) {
    private val thread = HandlerThread("panelink-decoder").apply { start() }
    private val freeInputs = LinkedBlockingQueue<Int>()
    private val codec = MediaCodec.createDecoderByType(MIME)

    @Volatile var failed = false
        private set

    @Volatile var rendered = false
        private set

    init {
        codec.setCallback(object : MediaCodec.Callback() {
            override fun onInputBufferAvailable(codec: MediaCodec, index: Int) {
                freeInputs.put(index)
            }

            override fun onOutputBufferAvailable(codec: MediaCodec, index: Int, info: MediaCodec.BufferInfo) {
                try {
                    codec.releaseOutputBuffer(index, true)
                } catch (e: IllegalStateException) {
                    failed = true
                    return
                }
                if (!rendered) {
                    rendered = true
                    onFirstFrame()
                }
            }

            override fun onError(codec: MediaCodec, e: MediaCodec.CodecException) {
                failed = true
            }

            override fun onOutputFormatChanged(codec: MediaCodec, format: MediaFormat) {}
        }, Handler(thread.looper))

        // SPS and PPS arrive in the stream, ahead of every keyframe.
        val format = MediaFormat.createVideoFormat(MIME, width, height)
        format.setInteger(MediaFormat.KEY_PRIORITY, 0) // realtime
        format.setInteger(MediaFormat.KEY_OPERATING_RATE, fps)
        format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, width * height)
        if (codec.codecInfo.getCapabilitiesForType(MIME).isFeatureSupported(CodecCapabilities.FEATURE_LowLatency)) {
            format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
        }
        codec.configure(format, surface, null, 0)
        codec.start()
    }

    /** Queue one access unit. A decoder that cannot take it is marked [failed]. */
    fun decode(data: ByteArray, offset: Int, length: Int, ptsUs: Long, keyframe: Boolean) {
        try {
            val index = freeInputs.poll(1, TimeUnit.SECONDS)
            val buffer = index?.let { codec.getInputBuffer(it) }
            if (index == null || buffer == null || length > buffer.capacity()) {
                failed = true
                return
            }
            buffer.clear()
            buffer.put(data, offset, length)
            val flags = if (keyframe) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0
            codec.queueInputBuffer(index, 0, length, ptsUs, flags)
        } catch (e: IllegalStateException) {
            failed = true
        }
    }

    fun release() {
        codec.release()
        thread.quitSafely()
    }

    private companion object {
        const val MIME = MediaFormat.MIMETYPE_VIDEO_AVC
    }
}
