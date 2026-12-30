package com.symudo.blockclip

import com.intellij.openapi.actionSystem.ActionManager
import com.intellij.openapi.actionSystem.ActionPlaces
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.actionSystem.CommonDataKeys
import com.intellij.openapi.actionSystem.DataContext
import com.intellij.openapi.actionSystem.DataKey
import com.intellij.openapi.actionSystem.Presentation
import com.intellij.openapi.editor.Editor
import com.intellij.openapi.editor.SelectionModel
import com.intellij.openapi.vfs.VirtualFile
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertSame
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import sun.misc.Unsafe
import java.io.InputStream
import java.io.OutputStream
import java.lang.reflect.Proxy

class BlockClipActionSupportTest {

    private val stubActionManager: ActionManager by lazy {
        val field = Unsafe::class.java.getDeclaredField("theUnsafe")
        field.isAccessible = true
        val unsafe = field.get(null) as Unsafe
        val implClass = Class.forName("com.intellij.openapi.actionSystem.impl.ActionManagerImpl")
        unsafe.allocateInstance(implClass) as ActionManager
    }

    private class StubVirtualFile(
        private val fileName: String,
        private val valid: Boolean = true
    ) : VirtualFile() {
        override fun getName(): String = fileName
        override fun getFileSystem() = throw UnsupportedOperationException()
        override fun getPath(): String = "/project/$fileName"
        override fun isWritable(): Boolean = false
        override fun isDirectory(): Boolean = false
        override fun isValid(): Boolean = valid
        override fun getParent(): VirtualFile? = null
        override fun getChildren(): Array<VirtualFile> = emptyArray()
        override fun getOutputStream(requestor: Any?, newModificationStamp: Long, newTimeStamp: Long): OutputStream =
            throw UnsupportedOperationException()
        override fun contentsToByteArray(): ByteArray = ByteArray(0)
        override fun getTimeStamp(): Long = 0
        override fun getLength(): Long = 0
        override fun refresh(asynchronous: Boolean, recursive: Boolean, postRunnable: Runnable?) {}
        override fun getInputStream(): InputStream = throw UnsupportedOperationException()
    }

    private fun stubEditor(disposed: Boolean = false, hasSelection: Boolean = true): Editor {
        val selectionModel = Proxy.newProxyInstance(
            SelectionModel::class.java.classLoader,
            arrayOf(SelectionModel::class.java)
        ) { _, method, _ ->
            when (method.name) {
                "hasSelection" -> hasSelection
                else -> throw UnsupportedOperationException(method.name)
            }
        } as SelectionModel

        return Proxy.newProxyInstance(
            Editor::class.java.classLoader,
            arrayOf(Editor::class.java)
        ) { _, method, _ ->
            when (method.name) {
                "isDisposed" -> disposed
                "getSelectionModel" -> selectionModel
                "getDocument" -> throw AssertionError("Editor fallback should not read document")
                else -> throw UnsupportedOperationException(method.name)
            }
        } as Editor
    }

    private fun mapDataContext(vararg entries: Pair<DataKey<*>, Any?>): DataContext {
        val map = entries.associate { (k, v) -> k.name to v }
        return DataContext { dataId -> map[dataId] }
    }

    private fun eventFor(place: String, dataContext: DataContext): AnActionEvent {
        return AnActionEvent(null, dataContext, place, Presentation(), stubActionManager, 0)
    }

    @Test
    fun testNotificationGroupIdConstant() {
        assertEquals("BlockClip Notification", BlockClipActionSupport.NOTIFICATION_GROUP_ID)
    }

    @Test
    fun testIsPopupPlace() {
        assertTrue(BlockClipActionSupport.isPopupPlace(ActionPlaces.PROJECT_VIEW_POPUP))
        assertTrue(BlockClipActionSupport.isPopupPlace(ActionPlaces.EDITOR_TAB_POPUP))
        assertTrue(BlockClipActionSupport.isPopupPlace(ActionPlaces.EDITOR_POPUP))
        assertFalse(BlockClipActionSupport.isPopupPlace(ActionPlaces.MAIN_MENU))
        assertFalse(BlockClipActionSupport.isPopupPlace(ActionPlaces.KEYBOARD_SHORTCUT))
    }

    @Test
    fun testGetTargetEntriesRespectsRequireValid() {
        val validFile = StubVirtualFile("Valid.kt", valid = true)
        val invalidFile = StubVirtualFile("Deleted.kt", valid = false)
        val arrayCtx = mapDataContext(CommonDataKeys.VIRTUAL_FILE_ARRAY to arrayOf(validFile, invalidFile))
        val arrayEvent = eventFor(ActionPlaces.PROJECT_VIEW_POPUP, arrayCtx)

        assertEquals(listOf(validFile), BlockClipActionSupport.getTargetEntries(arrayEvent, requireValid = true))
        assertEquals(
            listOf(validFile, invalidFile),
            BlockClipActionSupport.getTargetEntries(arrayEvent, requireValid = false)
        )

        val singleInvalidCtx = mapDataContext(CommonDataKeys.VIRTUAL_FILE to invalidFile)
        val singleInvalidEvent = eventFor(ActionPlaces.PROJECT_VIEW_POPUP, singleInvalidCtx)

        assertEquals(
            emptyList<VirtualFile>(),
            BlockClipActionSupport.getTargetEntries(singleInvalidEvent, requireValid = true)
        )
        assertEquals(
            listOf(invalidFile),
            BlockClipActionSupport.getTargetEntries(singleInvalidEvent, requireValid = false)
        )
    }

    @Test
    fun testGetTargetEntriesRespectsIncludeEditorFallbackAndPopupGuard() {
        val editor = stubEditor()
        val editorCtx = mapDataContext(CommonDataKeys.EDITOR to editor)

        // includeEditorFallback = false must not touch editor.document
        assertEquals(
            emptyList<VirtualFile>(),
            BlockClipActionSupport.getTargetEntries(
                eventFor(ActionPlaces.KEYBOARD_SHORTCUT, editorCtx),
                requireValid = false,
                includeEditorFallback = false
            )
        )

        // PROJECT_VIEW_POPUP and EDITOR_TAB_POPUP must short-circuit before editor fallback
        assertEquals(
            emptyList<VirtualFile>(),
            BlockClipActionSupport.getTargetEntries(
                eventFor(ActionPlaces.PROJECT_VIEW_POPUP, editorCtx),
                requireValid = true,
                includeEditorFallback = true
            )
        )
        assertEquals(
            emptyList<VirtualFile>(),
            BlockClipActionSupport.getTargetEntries(
                eventFor(ActionPlaces.EDITOR_TAB_POPUP, editorCtx),
                requireValid = true,
                includeEditorFallback = true
            )
        )
    }

    @Test
    fun testGetSelectionEditorPopupGuardsAndSelectionChecks() {
        val activeEditor = stubEditor(disposed = false, hasSelection = true)
        val noSelectionEditor = stubEditor(disposed = false, hasSelection = false)
        val disposedEditor = stubEditor(disposed = true, hasSelection = true)

        val activeCtx = mapDataContext(CommonDataKeys.EDITOR to activeEditor)
        assertNull(BlockClipActionSupport.getSelectionEditor(eventFor(ActionPlaces.PROJECT_VIEW_POPUP, activeCtx)))
        assertNull(BlockClipActionSupport.getSelectionEditor(eventFor(ActionPlaces.EDITOR_TAB_POPUP, activeCtx)))
        assertSame(activeEditor, BlockClipActionSupport.getSelectionEditor(eventFor(ActionPlaces.EDITOR_POPUP, activeCtx)))
        assertSame(activeEditor, BlockClipActionSupport.getSelectionEditor(eventFor(ActionPlaces.KEYBOARD_SHORTCUT, activeCtx)))

        val noSelCtx = mapDataContext(CommonDataKeys.EDITOR to noSelectionEditor)
        assertNull(BlockClipActionSupport.getSelectionEditor(eventFor(ActionPlaces.EDITOR_POPUP, noSelCtx)))

        val disposedCtx = mapDataContext(CommonDataKeys.EDITOR to disposedEditor)
        assertNull(BlockClipActionSupport.getSelectionEditor(eventFor(ActionPlaces.EDITOR_POPUP, disposedCtx)))
    }
}
