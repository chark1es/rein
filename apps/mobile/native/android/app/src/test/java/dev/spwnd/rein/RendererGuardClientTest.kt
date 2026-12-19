package dev.spwnd.rein

import android.webkit.WebViewClient
import java.lang.reflect.Modifier
import org.junit.Assert.assertTrue
import org.junit.Test

class RendererGuardClientTest {
  /**
   * Every call the WebView can make on its client must reach wry's client:
   * one left on the base class would silently skip wry's override (the asset
   * protocol, IPC and interface updates live in `shouldInterceptRequest`).
   */
  @Test
  fun everyClientCallIsForwarded() {
    val missing =
      WebViewClient::class.java.declaredMethods
        .filter { Modifier.isPublic(it.modifiers) || Modifier.isProtected(it.modifiers) }
        .filter { !Modifier.isFinal(it.modifiers) && !Modifier.isStatic(it.modifiers) }
        .filter { method ->
          runCatching {
            RendererGuardClient::class.java.getDeclaredMethod(method.name, *method.parameterTypes)
          }.isFailure
        }
        .map { method -> "${method.name}(${method.parameterTypes.joinToString { it.simpleName }})" }
    assertTrue("not forwarded: $missing", missing.isEmpty())
  }
}
