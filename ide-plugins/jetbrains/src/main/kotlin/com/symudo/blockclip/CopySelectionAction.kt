package com.symudo.blockclip

import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.editor.Editor
import com.intellij.openapi.fileEditor.FileDocumentManager
import com.intellij.openapi.ide.CopyPasteManager
import com.intellij.openapi.project.DumbAware
import java.awt.datatransfer.StringSelection

/**
 * 编辑器内独立右键动作：复制当前选中的代码片段（与 VS Code copySelection 100% 对齐）。
 */
class CopySelectionAction : AnAction(), DumbAware {

    override fun getActionUpdateThread(): ActionUpdateThread = ActionUpdateThread.BGT

    override fun update(e: AnActionEvent) {
        val editor = BlockClipActionSupport.getSelectionEditor(e)
        e.presentation.isEnabledAndVisible = editor != null
        e.presentation.text = BlockClipBundle.message("action.CopySelection.text")
        e.presentation.description = BlockClipBundle.message("action.CopySelection.description")
    }

    override fun actionPerformed(e: AnActionEvent) {
        val editor = BlockClipActionSupport.getSelectionEditor(e) ?: return
        copyEditorSelection(e.project, editor)
    }

    companion object {
        fun copyEditorSelection(project: com.intellij.openapi.project.Project?, editor: Editor): Boolean {
            if (editor.isDisposed || (project != null && project.isDisposed)) return false
            val selectionModel = editor.selectionModel
            val selectedText = selectionModel.selectedText ?: ""
            val document = editor.document
            val startLineIdx = document.getLineNumber(selectionModel.selectionStart)
            val endLineIdx = document.getLineNumber(selectionModel.selectionEnd)
            val endCol = selectionModel.selectionEnd - document.getLineStartOffset(endLineIdx)
            val lineRange = MarkdownFormatter.formatLineRange(startLineIdx, endLineIdx, endCol)

            val file = FileDocumentManager.getInstance().getFile(document) ?: return false
            val maxSizeMB = BlockClipSettings.getCurrentMaxSizeMB()
            val maxLength = BlockClipSettings.getCurrentMaxLength()
            val formatted = MarkdownFormatter.formatSelection(file, project, selectedText, lineRange)
            if (formatted.length.toLong() > maxLength) {
                BlockClipActionSupport.notify(
                    project,
                    BlockClipBundle.message("notification.error.too.large", maxSizeMB),
                    NotificationType.WARNING
                )
                return true
            }

            CopyPasteManager.getInstance().setContents(StringSelection(formatted))
            val stats = MarkdownFormatter.formatStats(formatted)
            BlockClipActionSupport.notify(
                project,
                BlockClipBundle.message("notification.copied.snippet", file.name, lineRange, stats),
                NotificationType.INFORMATION
            )
            return true
        }
    }
}
