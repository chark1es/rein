package dev.spwnd.rein

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class HomeWidgetRulesTest {
  @Test
  fun aWidgetOpensOnlyReinsOwnThreadLinks() {
    for (link in listOf(
      "rein://thread/th_1",
      "rein://thread/m_1/th_1",
      "rein://thread/th_1%40%40local",
    )) {
      assertEquals(link, HomeWidgetRules.threadLink(link))
    }
    for (text in listOf(
      "https://example.com",
      "rein://connect?daemon=x",
      "rein://thread",
      "rein://thread/",
      "rein://thread@example.com/th_1",
      "rein://thread/th_1?token=x",
      "intent://thread/th_1",
      "not a link",
      "",
    )) {
      assertNull(text, HomeWidgetRules.threadLink(text))
    }
  }

  @Test
  fun rowsThatDoNotFitAreLeftOut() {
    fun rows(height: Int) =
      HomeWidgetRules.fittingRows(height, 5, value = true, detail = false, progress = true)
    assertEquals(0, rows(56))
    assertEquals(0, rows(110))
    assertEquals(2, rows(152))
    assertEquals(5, rows(400))
    // The launcher said nothing: show them all.
    assertEquals(5, rows(0))
  }
}
