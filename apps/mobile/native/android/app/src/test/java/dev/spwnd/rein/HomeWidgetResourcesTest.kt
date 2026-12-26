package dev.spwnd.rein

import java.io.File
import javax.xml.parsers.DocumentBuilderFactory
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.w3c.dom.Element

/** The widget's words in every language, and where it may be placed (ADR-276). */
class HomeWidgetResourcesTest {
  private fun read(path: String): Element =
    DocumentBuilderFactory.newInstance().newDocumentBuilder()
      .parse(File("src/main/res/$path")).documentElement

  private fun strings(folder: String): Map<String, String> {
    val nodes = read("$folder/home_widget_strings.xml").getElementsByTagName("string")
    return (0 until nodes.length).map { nodes.item(it) as Element }
      .associate { it.getAttribute("name") to it.textContent }
  }

  @Test
  fun everyLanguageHasEveryWord() {
    val english = strings("values")
    assertTrue(english.isNotEmpty())
    for (folder in listOf("values", "values-es", "values-ja", "values-zh-rCN")) {
      val words = strings(folder)
      assertEquals(folder, english.keys, words.keys)
      for ((name, text) in words) assertTrue("$folder/$name is empty", text.isNotBlank())
    }
  }

  @Test
  fun theWidgetIsNeverOfferedToTheLockScreen() {
    fun attributes(folder: String): Map<String, String> {
      val nodes = read("$folder/home_widget_info.xml").attributes
      return (0 until nodes.length).associate { nodes.item(it).nodeName to nodes.item(it).nodeValue }
    }
    val category = "android:widgetCategory"
    val base = attributes("xml")
    val newer = attributes("xml-v36")
    assertEquals("home_screen", base[category])
    assertEquals("home_screen|not_keyguard", newer[category])
    // The two files differ in nothing else.
    assertEquals(base - category, newer - category)
  }
}
