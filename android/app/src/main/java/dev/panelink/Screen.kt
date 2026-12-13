package dev.panelink

import android.app.Activity
import android.graphics.Color
import android.view.Gravity
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.Button
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import android.window.OnBackInvokedCallback
import android.window.OnBackInvokedDispatcher

/**
 * What the tablet shows: the first screen, the pairing screen, or the video
 * with a way out on the back gesture. Every function may be called from any
 * thread.
 */
class Screen(private val activity: Activity, video: SurfaceView) {
    private val status = text(18f)
    private val instructions = text(22f).apply { text = "Connect your tablet to the laptop with a USB cable" }
    private val accept = button("Codes match")
    private val cancel = button("Cancel")

    /** Covers the video whenever there is something to say. */
    private val panel = column().apply {
        setBackgroundColor(Color.BLACK)
        addView(ImageView(activity).apply { setImageResource(R.drawable.ic_logo) }, wrap())
        addView(text(34f).apply { text = "Panelink" }, wrap())
        addView(instructions, wrap())
        addView(status, wrap())
        addView(accept, wrap())
        addView(cancel, wrap())
    }

    private val disconnect = button("Disconnect")
    private val keep = button("Keep using")

    /** Shown over the video by the back gesture. */
    private val menu = column().apply {
        setBackgroundColor(0xC0000000.toInt())
        addView(disconnect, wrap())
        addView(keep, wrap())
        visibility = View.GONE
    }

    /** Registered only while streaming; otherwise back leaves the app as usual. */
    private var back: OnBackInvokedCallback? = null

    val root = FrameLayout(activity).apply {
        addView(video)
        addView(panel, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        addView(menu, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
    }

    fun home(message: String = "Waiting for your laptop…") = update {
        show(message, instruct = true)
    }

    /** Dark until the computer is unlocked and sends video again. */
    fun locked() = update {
        show("Laptop locked, unlock to continue", instruct = false)
    }

    /** [onAccept] is null once this end has accepted and the other has not. */
    fun pairing(message: String, onAccept: (() -> Unit)?, onCancel: () -> Unit) = update {
        // The pairing screen has its own instructions.
        show(message, instruct = false)
        accept.visibility = if (onAccept == null) View.GONE else View.VISIBLE
        accept.setOnClickListener { onAccept?.invoke() }
        cancel.visibility = View.VISIBLE
        cancel.setOnClickListener { onCancel() }
    }

    fun streaming(onDisconnect: () -> Unit) = update {
        panel.visibility = View.GONE
        immersive(true)
        disconnect.setOnClickListener { onDisconnect() }
        keep.setOnClickListener { menu.visibility = View.GONE }
        if (back == null) {
            back = OnBackInvokedCallback {
                menu.visibility = if (menu.visibility == View.GONE) View.VISIBLE else View.GONE
            }.also {
                activity.onBackInvokedDispatcher.registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT, it
                )
            }
        }
    }

    private fun show(message: String, instruct: Boolean) {
        status.text = message
        instructions.visibility = if (instruct) View.VISIBLE else View.GONE
        accept.visibility = View.GONE
        cancel.visibility = View.GONE
        menu.visibility = View.GONE
        panel.visibility = View.VISIBLE
        back?.let { activity.onBackInvokedDispatcher.unregisterOnBackInvokedCallback(it) }
        back = null
        immersive(false)
    }

    /** Hide the system bars and keep the screen on, while streaming only. */
    private fun immersive(on: Boolean) {
        val window = activity.window
        if (on) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        else window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.insetsController?.apply {
            systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            if (on) hide(WindowInsets.Type.systemBars()) else show(WindowInsets.Type.systemBars())
        }
    }

    private fun update(change: () -> Unit) = activity.runOnUiThread(change)

    private fun column() = LinearLayout(activity).apply {
        orientation = LinearLayout.VERTICAL
        gravity = Gravity.CENTER
    }

    private fun text(size: Float) = TextView(activity).apply {
        gravity = Gravity.CENTER
        textSize = size
        setTextColor(Color.WHITE)
        setPadding(32, 16, 32, 16)
    }

    private fun button(label: String) = Button(activity).apply {
        text = label
        textSize = 20f
    }

    private fun wrap() = LinearLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT)
}
