package com.symudo.blockclip

import com.intellij.notification.NotificationAction
import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.application.ReadAction
import com.intellij.openapi.fileEditor.FileDocumentManager
import com.intellij.openapi.ide.CopyPasteManager
import com.intellij.openapi.progress.ProgressIndicator
import com.intellij.openapi.progress.ProgressManager
import com.intellij.openapi.progress.Task
import com.intellij.openapi.project.DumbAware
import java.awt.datatransfer.StringSelection
import java.io.File

private data class RelaySelectionPayload(
    val block: String,
    val title: String,
    val fileName: String,
    val lineRange: String
)

class SendToRelayAction : AnAction(), DumbAware {

    override fun getActionUpdateThread(): ActionUpdateThread = ActionUpdateThread.BGT

    override fun update(e: AnActionEvent) {
        val hasSelection = BlockClipActionSupport.getSelectionEditor(e) != null
        val hasTargets = BlockClipActionSupport.getTargetEntries(e, requireValid = false, includeEditorFallback = true).isNotEmpty()
        e.presentation.isEnabledAndVisible = hasSelection || hasTargets
        e.presentation.text = BlockClipBundle.message("action.SendToRelay.text")
        e.presentation.description = BlockClipBundle.message("action.SendToRelay.description")
    }

    override fun actionPerformed(e: AnActionEvent) {
        val project = e.project
        val selectionEditor = BlockClipActionSupport.getSelectionEditor(e)

        val requestJson: String
        val fallbackCopy: () -> Unit

        if (selectionEditor != null) {
            val snippetPayload = ReadAction.compute<RelaySelectionPayload?, Throwable> {
                val doc = selectionEditor.document
                val vf = FileDocumentManager.getInstance().getFile(doc) ?: return@compute null
                val sel = selectionEditor.selectionModel
                val selectedText = sel.selectedText ?: return@compute null
                val startLine = doc.getLineNumber(sel.selectionStart)
                val endLine = doc.getLineNumber(sel.selectionEnd)
                val endCol = sel.selectionEnd - doc.getLineStartOffset(endLine)
                val lineRange = MarkdownFormatter.formatLineRange(startLine, endLine, endCol)
                val block = MarkdownFormatter.formatSelection(vf, project, selectedText, lineRange)
                val relPath = MarkdownFormatter.getRelativePath(vf, project)
                val title = "${File(relPath).name} ($lineRange)"
                RelaySelectionPayload(
                    block = block,
                    title = title,
                    fileName = vf.name,
                    lineRange = lineRange
                )
            }
            if (snippetPayload == null) {
                BlockClipActionSupport.notify(project, BlockClipBundle.message("notification.error.no.selection"), NotificationType.WARNING)
                return
            }
            requestJson = RelayPipeClient.buildIngestTextJson(
                text = snippetPayload.block,
                title = snippetPayload.title,
                source = "JetBrains"
            )
            fallbackCopy = {
                if (project == null || !project.isDisposed) {
                    val maxSizeMB = BlockClipSettings.getCurrentMaxSizeMB()
                    val maxLength = BlockClipSettings.getCurrentMaxLength()
                    if (snippetPayload.block.length.toLong() > maxLength) {
                        BlockClipActionSupport.notify(
                            project,
                            BlockClipBundle.message("notification.error.too.large", maxSizeMB),
                            NotificationType.WARNING
                        )
                    } else {
                        CopyPasteManager.getInstance().setContents(StringSelection(snippetPayload.block))
                        val stats = MarkdownFormatter.formatStats(snippetPayload.block)
                        BlockClipActionSupport.notify(
                            project,
                            BlockClipBundle.message("notification.copied.snippet", snippetPayload.fileName, snippetPayload.lineRange, stats),
                            NotificationType.INFORMATION
                        )
                    }
                }
            }
        } else {
            val targets = BlockClipActionSupport.getTargetEntries(e, requireValid = false, includeEditorFallback = true)
            if (targets.isEmpty()) {
                BlockClipActionSupport.notify(project, BlockClipBundle.message("notification.error.no.path"), NotificationType.WARNING)
                return
            }
            val paths = targets.map { it.path }
            val dirtyOverrides = ReadAction.compute<Map<String, String>, Throwable> {
                val fdm = FileDocumentManager.getInstance()
                val map = LinkedHashMap<String, String>()
                for (doc in fdm.unsavedDocuments) {
                    val vf = fdm.getFile(doc) ?: continue
                    if (vf.isInLocalFileSystem) {
                        map[vf.path] = doc.text
                    }
                }
                map
            }
            val title = if (targets.size == 1) {
                targets[0].name
            } else {
                project?.name ?: "jetbrains_${targets.size}_items"
            }
            requestJson = RelayPipeClient.buildIngestPathsJson(
                paths = paths,
                dirtyOverrides = dirtyOverrides,
                title = title,
                source = "JetBrains"
            )
            fallbackCopy = {
                CopyAsArchiveAction.copyTargetsAsArchive(project, targets)
            }
        }

        ProgressManager.getInstance().run(object : Task.Backgroundable(
            project,
            BlockClipBundle.message("progress.sending.relay"),
            false
        ) {
            override fun run(indicator: ProgressIndicator) {
                indicator.isIndeterminate = true
                val result = RelayPipeClient.pushWithAutoStart(requestJson)
                if (result.ok && result.response != null) {
                    val r = result.response
                    val launchHint = if (result.autoLaunched) BlockClipBundle.message("notification.relay.autolaunched") else ""
                    val msg = BlockClipBundle.message(
                        "notification.relay.sent",
                        launchHint,
                        r.title ?: "ClipRelay",
                        r.fileCount ?: 1
                    )
                    BlockClipActionSupport.notify(project, msg, NotificationType.INFORMATION)
                } else {
                    val fallbackBtn = NotificationAction.createSimpleExpiring(
                        BlockClipBundle.message("notification.relay.fallback.copy")
                    ) {
                        fallbackCopy()
                    }
                    BlockClipActionSupport.notify(
                        project,
                        BlockClipBundle.message("notification.relay.error", RelayPipeErrorFormatter.formatError(result)),
                        NotificationType.WARNING,
                        fallbackBtn
                    )
                }
            }
        })
    }
}
