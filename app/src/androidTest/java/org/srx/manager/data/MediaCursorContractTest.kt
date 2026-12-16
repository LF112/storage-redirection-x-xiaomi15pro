package org.srx.manager.data

import android.content.ContentResolver
import android.database.ContentObserver
import android.database.Cursor
import android.database.CursorWindow
import android.database.MatrixCursor
import android.os.Bundle
import org.junit.Assert.*
import org.junit.Test

class MediaCursorContractTest {
  private val type = Class.forName("org.srx.hook.Hooker\$FilteringCursor")
  private val pageType = Class.forName("org.srx.hook.Hooker\$QueryPage")

  private class Source : MatrixCursor(arrayOf("_id", "relative_path", "bucket_id", "_data")) {
    fun signal() = onChange(false)
  }

  @Test
  fun windowPreservesRewrittenValues() {
    val base = Source()
    base.addRow(arrayOf<Any?>(1, "hidden/", "11", "/hidden"))
    base.addRow(arrayOf<Any?>(2, null, null, "/source"))
    base.addRow(arrayOf<Any?>(3, "plain/", 17L, "/other"))
    val orig =
        Bundle().apply {
          putInt(ContentResolver.EXTRA_TOTAL_COUNT, 12)
          putStringArray(
              ContentResolver.EXTRA_HONORED_ARGS,
              arrayOf(ContentResolver.QUERY_ARG_LIMIT),
          )
        }
    base.extras = orig
    val view =
        type.declaredConstructors
            .single()
            .apply { isAccessible = true }
            .newInstance(
                base,
                3,
                intArrayOf(1, 2),
                arrayOf(null, "/visible", null),
                3,
                arrayOf(null, "visible/", null),
                1,
                arrayOf(null, "12345", null),
                2,
                arrayOf("_id", "relative_path", "bucket_id"),
                pageType.getDeclaredField("ALL").apply { isAccessible = true }.get(null),
            ) as android.database.AbstractCursor
    view.use {
      assertTrue(it.moveToFirst())
      assertEquals(2, it.getInt(0))
      assertFalse(it.isNull(1))
      assertFalse(it.isNull(2))
      assertEquals("visible/", it.getString(1))
      assertEquals(Cursor.FIELD_TYPE_STRING, it.getType(2))
      assertEquals(12345L, it.getLong(2))
      assertEquals(12345.0, it.getDouble(2), 0.0)
      assertThrows(android.database.CursorIndexOutOfBoundsException::class.java) { it.getString(3) }
      CursorWindow("filtered").use { window ->
        view.fillWindow(0, window)
        assertEquals(2, window.numRows)
        assertEquals("visible/", window.getString(0, 1))
        assertEquals("12345", window.getString(0, 2))
        assertEquals(17L, window.getLong(1, 2))
      }
      assertTrue(it.moveToLast())
      assertEquals(3, it.getInt(0))
      assertEquals(17L, it.getLong(2))
      assertEquals(-1, it.extras.getInt(ContentResolver.EXTRA_TOTAL_COUNT))
      assertEquals(12, orig.getInt(ContentResolver.EXTRA_TOTAL_COUNT))
      assertTrue(it.extras.getStringArray(ContentResolver.EXTRA_HONORED_ARGS)!!.isEmpty())
      assertFalse(it.requery())
      var events = 0
      val observer =
          object : ContentObserver(null) {
            override fun onChange(selfChange: Boolean) {
              events++
            }
          }
      it.registerContentObserver(observer)
      base.signal()
      it.unregisterContentObserver(observer)
      base.signal()
      assertEquals(1, events)
    }
    assertTrue(base.isClosed)
  }

  @Test
  fun deferredPageWithoutPathColumnKeepsOnlySafeMetadata() {
    val base = MatrixCursor(arrayOf("_id"))
    base.addRow(arrayOf(1))
    base.addRow(arrayOf(2))
    base.extras =
        Bundle().apply {
          putInt(ContentResolver.EXTRA_TOTAL_COUNT, 2)
          putStringArray(
              ContentResolver.EXTRA_HONORED_ARGS,
              arrayOf(
                  ContentResolver.QUERY_ARG_SQL_SORT_ORDER,
                  ContentResolver.QUERY_ARG_SQL_LIMIT,
              ),
          )
        }
    val query =
        Bundle().apply {
          putInt(ContentResolver.QUERY_ARG_LIMIT, 1)
          putInt(ContentResolver.QUERY_ARG_OFFSET, 0)
        }
    val page =
        pageType
            .getDeclaredMethod("parse", Bundle::class.java)
            .apply { isAccessible = true }
            .invoke(null, query)
    val wrap = type.declaredMethods.single { it.name == "wrap" }.apply { isAccessible = true }
    val view = wrap.invoke(null, base, 10123, null, false, null, page) as Cursor
    view.use {
      assertEquals(0, it.count)
      assertEquals(-1, it.extras.getInt(ContentResolver.EXTRA_TOTAL_COUNT))
      assertEquals(2, base.extras.getInt(ContentResolver.EXTRA_TOTAL_COUNT))
      assertArrayEquals(
          arrayOf(
              ContentResolver.QUERY_ARG_SQL_SORT_ORDER,
              ContentResolver.QUERY_ARG_LIMIT,
              ContentResolver.QUERY_ARG_OFFSET,
          ),
          it.extras.getStringArray(ContentResolver.EXTRA_HONORED_ARGS),
      )
    }
    assertTrue(base.isClosed)
  }
}
