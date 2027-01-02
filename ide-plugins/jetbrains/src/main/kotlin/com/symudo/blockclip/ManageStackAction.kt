package com.symudo.blockclip

import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.fileEditor.FileEditorManager
import com.intellij.openapi.fileEditor.OpenFileDescriptor
import com.intellij.openapi.project.DumbAware
import com.intellij.openapi.project.Project
import com.intellij.openapi.ui.popup.JBPopupFactory
import com.intellij.openapi.ui.popup.PopupStep
import com.intellij.openapi.ui.popup.util.BaseListPopupStep

class ManageStackAction : AnAction(), DumbAware {

    override fun getActionUpdateThread(): ActionUpdateThread = ActionUpdateThread.BGT

    override fun update(e: AnActionEvent) {
        val project = e.project
        val count = if (project != null && !project.isDisposed) ClipStackService.getInstance(project).count() else 0
        e.presentation.isEnabled = count > 0
        e.presentation.text = BlockClipBundle.message("action.ManageStack.text")
    }

    override fun actionPerformed(e: AnActionEvent) {
        val project = e.project ?: return
        showManagePopup(project)
    }

    companion object {
        internal const val ACTION_SEND_TO_RELAY = "sendToRelay"
        internal const val ACTION_COPY_AS_ARCHIVE = "copyAsArchive"
        internal const val ACTION_COPY = "copy"
        internal const val ACTION_CLEAR = "clear"

        internal data class PopupEntry(val title: String, val item: ClipItem?, val actionId: String? = null)

        internal fun buildPopupEntries(
            items: List<ClipItem>,
            messageProvider: (String) -> String = { key -> BlockClipBundle.message(key) }
        ): List<PopupEntry> {
            val entries = mutableListOf<PopupEntry>()
            entries.add(PopupEntry(messageProvider("action.SendStackToRelay.text"), null, ACTION_SEND_TO_RELAY))
            entries.add(PopupEntry(messageProvider("action.CopyStackAsArchive.text"), null, ACTION_COPY_AS_ARCHIVE))
            entries.add(PopupEntry(messageProvider("action.CopyStack.text"), null, ACTION_COPY))
            entries.add(PopupEntry(messageProvider("action.ClearStack.text"), null, ACTION_CLEAR))

            val wholeFileLabel = messageProvider("label.whole.file")
            items.forEachIndexed { index, item ->
                val tag = if (item.isSnippet) "(${item.lineRange})" else "($wholeFileLabel)"
                entries.add(PopupEntry("${index + 1}. ${item.relativePath} $tag - ${item.previewText}", item))
            }
            return entries
        }

        internal fun dispatchTopAction(
            project: Project,
            actionId: String?,
            onSendToRelay: (Project) -> Unit = { SendStackToRelayAction.executeSendStackToRelay(it) },
            onCopyAsArchive: (Project) -> Unit = { CopyStackAsArchiveAction.executeCopyStackAsArchive(it) },
            onCopy: (Project) -> Unit = { CopyStackAction.executeCopyStack(it) },
            onClear: (Project) -> Unit = { ClearStackAction.executeClearStack(it) }
        ): Boolean {
            if (project.isDisposed) return false
            return when (actionId) {
                ACTION_SEND_TO_RELAY -> {
                    onSendToRelay(project)
                    true
                }
                ACTION_COPY_AS_ARCHIVE -> {
                    onCopyAsArchive(project)
                    true
                }
                ACTION_COPY -> {
                    onCopy(project)
                    true
                }
                ACTION_CLEAR -> {
                    onClear(project)
                    true
                }
                else -> false
            }
        }

        fun showManagePopup(project: Project) {
            val stackService = ClipStackService.getInstance(project)
            val items = stackService.getItems()

            if (items.isEmpty()) {
                BlockClipActionSupport.notify(project, BlockClipBundle.message("notification.stack.empty"), NotificationType.WARNING)
                return
            }

            val entries = buildPopupEntries(items)

            val step = object : BaseListPopupStep<PopupEntry>(
                BlockClipBundle.message("title.manage.stack", items.size),
                entries
            ) {
                override fun getTextFor(value: PopupEntry): String = value.title

                // 必须覆写 hasSubstep，否则 IntelliJ Popup 框架不会展开二级“跳转 / 删除”子菜单
                override fun hasSubstep(selectedValue: PopupEntry?): Boolean = selectedValue?.item != null

                override fun onChosen(selectedValue: PopupEntry?, finalChoice: Boolean): PopupStep<*>? {
                    if (selectedValue == null) return FINAL_CHOICE

                    if (selectedValue.item == null) {
                        return doFinalStep {
                            dispatchTopAction(project, selectedValue.actionId)
                        }
                    }

                    val item = selectedValue.item
                    val jumpLabel = BlockClipBundle.message("action.jump.to.item")
                    val removeLabel = BlockClipBundle.message("action.remove.item")

                    return object : BaseListPopupStep<String>(
                        item.relativePath,
                        listOf(jumpLabel, removeLabel)
                    ) {
                        override fun onChosen(actionTitle: String?, finalChoice2: Boolean): PopupStep<*>? {
                            return doFinalStep {
                                if (project.isDisposed) return@doFinalStep
                                if (actionTitle == removeLabel) {
                                    stackService.removeById(item.id)
                                    BlockClipActionSupport.notify(
                                        project,
                                        BlockClipBundle.message("notification.stack.item.removed"),
                                        NotificationType.INFORMATION
                                    )
                                } else if (actionTitle == jumpLabel) {
                                    if (!item.file.isValid) {
                                        BlockClipActionSupport.notify(
                                            project,
                                            BlockClipBundle.message("notification.file.not.found", item.relativePath),
                                            NotificationType.WARNING
                                        )
                                    } else {
                                        val editorManager = FileEditorManager.getInstance(project)
                                        val startLineZeroBased = MarkdownFormatter.parseStartLineZeroBased(item.lineRange)
                                        val descriptor = OpenFileDescriptor(project, item.file, startLineZeroBased, 0)
                                        if (editorManager.openTextEditor(descriptor, true) == null) {
                                            editorManager.openFile(item.file, true)
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            val popup = JBPopupFactory.getInstance().createListPopup(step, 15)
            popup.showCenteredInCurrentWindow(project)
        }
    }
}
