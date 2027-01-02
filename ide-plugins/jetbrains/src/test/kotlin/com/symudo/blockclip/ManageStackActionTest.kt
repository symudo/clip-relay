package com.symudo.blockclip

import com.intellij.notification.Notification
import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionManager
import com.intellij.openapi.actionSystem.ActionPlaces
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.actionSystem.DataContext
import com.intellij.openapi.actionSystem.Presentation
import com.intellij.openapi.project.Project
import com.intellij.openapi.vfs.VirtualFile
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import sun.misc.Unsafe
import java.io.File
import java.io.InputStream
import java.io.InputStreamReader
import java.io.OutputStream
import java.lang.reflect.Proxy
import java.nio.charset.StandardCharsets
import java.util.Properties

class ManageStackActionTest {

    private val stubActionManager: ActionManager by lazy {
        val field = Unsafe::class.java.getDeclaredField("theUnsafe")
        field.isAccessible = true
        val unsafe = field.get(null) as Unsafe
        val implClass = Class.forName("com.intellij.openapi.actionSystem.impl.ActionManagerImpl")
        unsafe.allocateInstance(implClass) as ActionManager
    }

    private class StubVirtualFile(private val fileName: String) : VirtualFile() {
        override fun getName(): String = fileName
        override fun getFileSystem() = throw UnsupportedOperationException()
        override fun getPath(): String = "/project/$fileName"
        override fun isWritable(): Boolean = false
        override fun isDirectory(): Boolean = false
        override fun isValid(): Boolean = true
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

    private fun stubProject(disposed: Boolean = false): Project {
        return Proxy.newProxyInstance(
            Project::class.java.classLoader,
            arrayOf(Project::class.java)
        ) { _, method, _ ->
            when (method.name) {
                "isDisposed" -> disposed
                "getName" -> "TestProject"
                "toString" -> "StubProject(disposed=$disposed)"
                else -> throw UnsupportedOperationException(method.name)
            }
        } as Project
    }

    private fun loadProperties(resourcePath: String): Properties {
        val stream = javaClass.classLoader.getResourceAsStream(resourcePath)
        assertNotNull(stream, "Missing resource bundle: $resourcePath")
        return Properties().apply {
            InputStreamReader(stream!!, StandardCharsets.UTF_8).use { load(it) }
        }
    }

    private fun sampleEvent(): AnActionEvent {
        return AnActionEvent(null, DataContext.EMPTY_CONTEXT, ActionPlaces.UNKNOWN, Presentation(), stubActionManager, 0)
    }

    @Test
    fun testPopupEntriesOrderAndLocalizedLabels() {
        val en = loadProperties("messages/BlockClipBundle.properties")
        val zh = loadProperties("messages/BlockClipBundle_zh_CN.properties")

        val item1 = ClipItem(
            file = StubVirtualFile("Main.kt"),
            relativePath = "src/Main.kt",
            language = "kotlin",
            isSnippet = false,
            previewText = "Whole file"
        )
        val item2 = ClipItem(
            file = StubVirtualFile("Helper.kt"),
            relativePath = "src/Helper.kt",
            language = "kotlin",
            isSnippet = true,
            lineRange = "lines 10-20",
            snippetContent = "fun help() {}",
            previewText = "fun help() {}"
        )

        val enEntries = ManageStackAction.buildPopupEntries(listOf(item1, item2)) { key ->
            en.getProperty(key) ?: error("Missing EN key $key")
        }
        assertEquals(6, enEntries.size)
        assertEquals(
            listOf(
                ManageStackAction.ACTION_SEND_TO_RELAY,
                ManageStackAction.ACTION_COPY_AS_ARCHIVE,
                ManageStackAction.ACTION_COPY,
                ManageStackAction.ACTION_CLEAR
            ),
            enEntries.take(4).map { it.actionId }
        )
        assertTrue(enEntries.take(4).all { it.item == null })
        assertEquals("Send Clip Stack Directly to ClipRelay App", enEntries[0].title)
        assertEquals("Copy Clip Stack as Full Archive (with Images/Binaries)", enEntries[1].title)
        assertEquals("Copy All in Clip Stack", enEntries[2].title)
        assertEquals("Clear Entire Clip Stack", enEntries[3].title)
        assertEquals(item1, enEntries[4].item)
        assertNull(enEntries[4].actionId)
        assertEquals(item2, enEntries[5].item)

        val zhEntries = ManageStackAction.buildPopupEntries(listOf(item1)) { key ->
            zh.getProperty(key) ?: error("Missing ZH key $key")
        }
        assertEquals("直推暂存栈到 ClipRelay 主软件", zhEntries[0].title)
        assertEquals("复制暂存栈为完整归档（含图片/二进制）", zhEntries[1].title)
        assertEquals("复制暂存栈中的所有代码", zhEntries[2].title)
        assertEquals("清空暂存栈", zhEntries[3].title)

        val enTooltip = en.getProperty("statusbar.clipStack.tooltip")
        val zhTooltip = zh.getProperty("statusbar.clipStack.tooltip")
        assertTrue(enTooltip.contains("send") && enTooltip.contains("export"), "EN tooltip should mention sending and exporting")
        assertTrue(zhTooltip.contains("直推") && zhTooltip.contains("导出"), "ZH tooltip should mention sending and exporting")
    }

    @Test
    fun testDispatchTopActionRoutesAllActionsAndGuardsDisposedProject() {
        val activeProject = stubProject(disposed = false)
        val invoked = mutableListOf<String>()

        assertTrue(
            ManageStackAction.dispatchTopAction(
                project = activeProject,
                actionId = ManageStackAction.ACTION_SEND_TO_RELAY,
                onSendToRelay = { invoked.add("sendToRelay") },
                onCopyAsArchive = { invoked.add("copyAsArchive") },
                onCopy = { invoked.add("copy") },
                onClear = { invoked.add("clear") }
            )
        )
        assertTrue(
            ManageStackAction.dispatchTopAction(
                project = activeProject,
                actionId = ManageStackAction.ACTION_COPY_AS_ARCHIVE,
                onSendToRelay = { invoked.add("sendToRelay") },
                onCopyAsArchive = { invoked.add("copyAsArchive") },
                onCopy = { invoked.add("copy") },
                onClear = { invoked.add("clear") }
            )
        )
        assertTrue(
            ManageStackAction.dispatchTopAction(
                project = activeProject,
                actionId = ManageStackAction.ACTION_COPY,
                onSendToRelay = { invoked.add("sendToRelay") },
                onCopyAsArchive = { invoked.add("copyAsArchive") },
                onCopy = { invoked.add("copy") },
                onClear = { invoked.add("clear") }
            )
        )
        assertTrue(
            ManageStackAction.dispatchTopAction(
                project = activeProject,
                actionId = ManageStackAction.ACTION_CLEAR,
                onSendToRelay = { invoked.add("sendToRelay") },
                onCopyAsArchive = { invoked.add("copyAsArchive") },
                onCopy = { invoked.add("copy") },
                onClear = { invoked.add("clear") }
            )
        )
        assertFalse(ManageStackAction.dispatchTopAction(activeProject, "unknown"))
        assertFalse(ManageStackAction.dispatchTopAction(activeProject, null))
        assertEquals(listOf("sendToRelay", "copyAsArchive", "copy", "clear"), invoked)

        val disposedProject = stubProject(disposed = true)
        val disposedInvoked = mutableListOf<String>()
        for (actionId in listOf(
            ManageStackAction.ACTION_SEND_TO_RELAY,
            ManageStackAction.ACTION_COPY_AS_ARCHIVE,
            ManageStackAction.ACTION_COPY,
            ManageStackAction.ACTION_CLEAR
        )) {
            assertFalse(
                ManageStackAction.dispatchTopAction(
                    project = disposedProject,
                    actionId = actionId,
                    onSendToRelay = { disposedInvoked.add("sendToRelay") },
                    onCopyAsArchive = { disposedInvoked.add("copyAsArchive") },
                    onCopy = { disposedInvoked.add("copy") },
                    onClear = { disposedInvoked.add("clear") }
                )
            )
        }
        assertTrue(disposedInvoked.isEmpty(), "Disposed project must not dispatch any top popup action")
    }

    private class RecordingNotification : Notification(
        BlockClipActionSupport.NOTIFICATION_GROUP_ID,
        "Export succeeded",
        NotificationType.INFORMATION
    ) {
        var expiredCalled: Boolean = false
            private set

        override fun expire() {
            expiredCalled = true
        }
    }

    @Test
    fun testClearStackNotificationActionExecutesAndChecksProjectDisposed() {
        val activeProject = stubProject(disposed = false)
        var clearedCount = 0
        val action = BlockClipActionSupport.createClearStackNotificationAction(activeProject, "Clear Stack") {
            clearedCount += 1
        }
        val notification = RecordingNotification()
        action.actionPerformed(sampleEvent(), notification)
        assertEquals(1, clearedCount)
        assertTrue(notification.expiredCalled, "Clear Stack notification action must expire notification after click")

        val disposedProject = stubProject(disposed = true)
        var disposedCleared = 0
        val disposedAction = BlockClipActionSupport.createClearStackNotificationAction(disposedProject, "Clear Stack") {
            disposedCleared += 1
        }
        val disposedNotification = RecordingNotification()
        disposedAction.actionPerformed(sampleEvent(), disposedNotification)
        assertEquals(0, disposedCleared, "Clear Stack notification action must be a no-op when project is disposed")
        assertTrue(disposedNotification.expiredCalled, "Expiring notification action still expires notification")
    }

    @Test
    fun testExportActionsAttachClearStackActionAndPreserveRelayFallback() {
        val srcDir = listOf(
            File("src/main/kotlin/com/symudo/blockclip"),
            File("ide-plugins/jetbrains/src/main/kotlin/com/symudo/blockclip")
        ).firstOrNull { it.isDirectory }
        assertNotNull(srcDir, "Expected JetBrains plugin Kotlin source directory")

        val copyStackSrc = File(srcDir, "CopyStackAction.kt").readText(StandardCharsets.UTF_8)
        val archiveSrc = File(srcDir, "CopyStackAsArchiveAction.kt").readText(StandardCharsets.UTF_8)
        val sendSrc = File(srcDir, "SendStackToRelayAction.kt").readText(StandardCharsets.UTF_8)

        assertTrue(copyStackSrc.contains("createClearStackNotificationAction(project)"))
        assertTrue(archiveSrc.contains("fun executeCopyStackAsArchive(project: Project)"))
        assertTrue(archiveSrc.contains("createClearStackNotificationAction(project)"))
        assertTrue(sendSrc.contains("fun executeSendStackToRelay(project: Project)"))
        assertTrue(sendSrc.contains("createClearStackNotificationAction(project)"))
        assertTrue(sendSrc.contains("notification.relay.fallback.copy"))
    }
}
