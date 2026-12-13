package dev.panelink

import android.view.MotionEvent
import android.view.View
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.atan2
import kotlin.math.cos
import kotlin.math.roundToInt
import kotlin.math.sin

/**
 * Turns touch and pen events on the video into InputEvent payloads. Android
 * already delivers moves once per vsync, with the samples in between as
 * history, so each MotionEvent is sent as it comes.
 */
class InputCapture(private val send: (ByteArray) -> Unit) :
    View.OnTouchListener, View.OnHoverListener, View.OnGenericMotionListener {
    private var penDown = false

    /** The pen leaving hover range, held back in case it is about to touch. */
    private var leave: Runnable? = null

    override fun onTouch(view: View, event: MotionEvent): Boolean {
        val action = event.actionMasked
        val down = action == MotionEvent.ACTION_DOWN || action == MotionEvent.ACTION_POINTER_DOWN
        // Android reports the hover ending just before the tip touches.
        if (down && isPen(event.getToolType(event.actionIndex))) view.removeCallbacks(leave)
        capture(view, event)
        return true
    }

    override fun onHover(view: View, event: MotionEvent): Boolean {
        view.removeCallbacks(leave)
        if (event.actionMasked == MotionEvent.ACTION_HOVER_EXIT) {
            val message = encode(view, event, CURRENT) ?: return true
            leave = Runnable { send(message) }
            view.postDelayed(leave, LEAVE_DELAY_MS)
        } else {
            capture(view, event)
        }
        return true
    }

    /** The pen's button, pressed or released without the pen moving. */
    override fun onGenericMotion(view: View, event: MotionEvent): Boolean {
        val action = event.actionMasked
        if (action != MotionEvent.ACTION_BUTTON_PRESS && action != MotionEvent.ACTION_BUTTON_RELEASE) return false
        capture(view, event)
        return true
    }

    private fun capture(view: View, event: MotionEvent) {
        for (sample in 0 until event.historySize) encode(view, event, sample)?.let(send)
        encode(view, event, CURRENT)?.let(send)
    }

    /** One moment of [event]: u64 time, u8 count, then 12 bytes per pointer. */
    private fun encode(view: View, event: MotionEvent, sample: Int): ByteArray? {
        val old = sample != CURRENT
        val time = if (old) event.getHistoricalEventTime(sample) else event.eventTime
        val count = minOf(event.pointerCount, MAX_POINTERS)
        val out = ByteBuffer.allocate(9 + 12 * count).order(ByteOrder.LITTLE_ENDIAN)
            .putLong(time * 1000)
            .put(0) // count, filled in below
        var written = 0
        for (i in 0 until count) {
            val tool = when (event.getToolType(i)) {
                MotionEvent.TOOL_TYPE_FINGER -> TOOL_FINGER
                MotionEvent.TOOL_TYPE_STYLUS -> TOOL_STYLUS
                MotionEvent.TOOL_TYPE_ERASER -> TOOL_ERASER
                else -> continue
            }
            val pen = tool != TOOL_FINGER
            val action = actionOf(event, i, pen) ?: continue
            fun axis(axis: Int) =
                if (old) event.getHistoricalAxisValue(axis, i, sample) else event.getAxisValue(axis, i)
            var tiltX = 0.0
            var tiltY = 0.0
            if (pen) {
                // Android gives the lean from upright and the direction the
                // tip points; Linux wants the lean along each axis.
                val lean = axis(MotionEvent.AXIS_TILT).toDouble()
                val towards = axis(MotionEvent.AXIS_ORIENTATION).toDouble()
                tiltX = Math.toDegrees(atan2(-sin(towards) * sin(lean), cos(lean)))
                tiltY = Math.toDegrees(atan2(cos(towards) * sin(lean), cos(lean)))
            }
            val button = pen &&
                event.buttonState and (MotionEvent.BUTTON_STYLUS_PRIMARY or MotionEvent.BUTTON_SECONDARY) != 0
            out.put(event.getPointerId(i).toByte())
                .put(tool.toByte())
                .put(action.toByte())
                .putShort(unit(axis(MotionEvent.AXIS_X) / (view.width - 1)))
                .putShort(unit(axis(MotionEvent.AXIS_Y) / (view.height - 1)))
                .putShort(unit(axis(MotionEvent.AXIS_PRESSURE)))
                .put(tiltX.roundToInt().coerceIn(-90, 90).toByte())
                .put(tiltY.roundToInt().coerceIn(-90, 90).toByte())
                .put(if (button) 1.toByte() else 0.toByte())
            written++
        }
        if (written == 0) return null
        out.put(8, written.toByte())
        return out.array().copyOf(out.position())
    }

    private fun actionOf(event: MotionEvent, index: Int, pen: Boolean): Int? {
        val changed = index == event.actionIndex
        val action = when (event.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> if (changed) DOWN else MOVE
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> when {
                !changed -> MOVE
                event.flags and MotionEvent.FLAG_CANCELED != 0 -> CANCEL
                else -> UP
            }
            MotionEvent.ACTION_MOVE -> MOVE
            MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_HOVER_EXIT -> CANCEL
            MotionEvent.ACTION_HOVER_ENTER, MotionEvent.ACTION_HOVER_MOVE -> HOVER
            MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE -> if (penDown) MOVE else HOVER
            else -> return null
        }
        if (pen && action != MOVE) penDown = action == DOWN
        return action
    }

    private fun isPen(toolType: Int) =
        toolType == MotionEvent.TOOL_TYPE_STYLUS || toolType == MotionEvent.TOOL_TYPE_ERASER

    /** 0..1 as the protocol's 0..65535. */
    private fun unit(value: Float): Short = (value.coerceIn(0f, 1f) * 65535).roundToInt().toShort()

    private companion object {
        const val CURRENT = -1
        const val LEAVE_DELAY_MS = 50L
        const val MAX_POINTERS = 16
        const val TOOL_FINGER = 0
        const val TOOL_STYLUS = 1
        const val TOOL_ERASER = 2
        const val DOWN = 0
        const val MOVE = 1
        const val UP = 2
        const val HOVER = 3
        const val CANCEL = 4
    }
}
