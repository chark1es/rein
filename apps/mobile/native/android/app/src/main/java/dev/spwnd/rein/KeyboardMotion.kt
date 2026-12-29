package dev.spwnd.rein

import android.animation.ValueAnimator
import android.view.View
import androidx.core.view.WindowInsetsAnimationCompat
import androidx.core.view.WindowInsetsCompat

/**
 * onPrepare sees the old padding. fitAboveKeyboard lays out the end padding
 * once before onStart. Only a translation changes as the keyboard travels.
 * Interactive changes with no duration keep the ordinary inset behaviour.
 */
internal class KeyboardMotion(private val content: View) :
  WindowInsetsAnimationCompat.Callback(WindowInsetsAnimationCompat.Callback.DISPATCH_MODE_CONTINUE_ON_SUBTREE) {
  private var active: WindowInsetsAnimationCompat? = null
  private var start = 0

  override fun onPrepare(animation: WindowInsetsAnimationCompat) {
    if (animation.typeMask and WindowInsetsCompat.Type.ime() == 0) return
    start = content.paddingBottom - content.translationY.toInt()
    content.translationY = 0f
    active = animation.takeIf { it.durationMillis > 0 && ValueAnimator.areAnimatorsEnabled() }
  }

  override fun onStart(
    animation: WindowInsetsAnimationCompat,
    bounds: WindowInsetsAnimationCompat.BoundsCompat,
  ): WindowInsetsAnimationCompat.BoundsCompat {
    if (animation === active) translate(0f)
    return bounds
  }

  override fun onProgress(
    insets: WindowInsetsCompat,
    runningAnimations: MutableList<WindowInsetsAnimationCompat>,
  ): WindowInsetsCompat {
    val animation = active ?: return insets
    if (animation in runningAnimations) {
      val duration = animation.durationMillis
      val fraction = (animation.fraction * duration / minOf(duration, 200L)).coerceIn(0f, 1f)
      translate(animation.interpolator?.getInterpolation(fraction) ?: fraction)
    }
    return insets
  }

  private fun translate(progress: Float) {
    content.translationY = ActivityRules.keyboardTranslation(start, content.paddingBottom, progress)
  }

  override fun onEnd(animation: WindowInsetsAnimationCompat) {
    if (animation !== active) return
    active = null
    content.translationY = 0f
  }
}
