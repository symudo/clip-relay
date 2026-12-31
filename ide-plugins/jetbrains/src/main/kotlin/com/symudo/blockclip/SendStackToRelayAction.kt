package com.symudo.blockclip

import com.intellij.notification.NotificationAction
import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionManager
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.progress.ProgressIndicator
import com.intellij.openapi.progress.ProgressManager
import com.intellij.openapi.progress.Task
import com.intellij.openapi.project.DumbAware

class SendStackToRelayAction : AnAction(), DumbAware {

    override fun getActionUpdateThread(): ActionUpdateThread = ActionUpdateThread.BGT

    override fun update(e: AnActionEvent) {
        val project = e.project
        val count = if (project != null && !project.isDisposed) ClipStackService.getInstance(project).count() else 0
        e.presentation.text = if (count > 0) {
            BlockClipBundle.message("action.SendStackToRelay.count.text", count)
        } else {
            BlockClipBundle.message("action.SendStackToRelay.text")
        }
        e.presentation.isEnabledAndVisible = true
    }

    override fun actionPerformed(e: AnActionEvent) {
        val project = e.project ?: return
        val items = ClipStackService.getInstance(project).getItems()
        if (items.isEmpty()) {
            BlockClipActionSupport.notify(project, BlockClipBundle.message("notification.stack.empty"), NotificationType.WARNING)
            return
        }

        ProgressManager.getInstance().run(object : Task.Backgroundable(
            project,
            BlockClipBundle.message("progress.sending.relay"),
            false
        ) {
            override fun run(indicator: ProgressIndicator) {
                indicator.isIndeterminate = true
                val entries = mutableListOf<IngestPipeEntry>()
                for (item in items) {
                    val rel = ArchiveEnvelopePacker.normalizeRelativePath(item.relativePath)
                    if (rel.isEmpty()) continue
                    if (item.isSnippet && item.snippetContent != null) {
                        val header = item.lineRange?.let { "// Snippet $rel ($it)\n" } ?: ""
                        entries.add(IngestPipeEntry(relativePath = rel, contentUtf8 = "$header${item.snippetContent}"))
                    } else {
                        val bytes = CopyAsArchiveAction.readBytesDirtyFirst(item.file, Long.MAX_VALUE)
                        if (bytes != null && bytes !== CopyAsArchiveAction.SIZE_LIMIT_EXCEEDED) {
                            entries.add(RelayPipeClient.entryFromBytes(rel, bytes))
                        }
                    }
                }
                if (entries.isEmpty()) {
                    BlockClipActionSupport.notify(project, BlockClipBundle.message("notification.stack.no.readable"), NotificationType.WARNING)
                    return
                }

                val requestJson = RelayPipeClient.buildIngestEntriesJson(
                    title = "${project.name}_stack",
                    entries = entries,
                    source = BlockClipBundle.message("relay.source.stack")
                )
                val result = RelayPipeClient.pushWithAutoStart(requestJson)
                if (result.ok && result.response != null) {
                    val r = result.response
                    val launchHint = if (result.autoLaunched) BlockClipBundle.message("notification.relay.autolaunched") else ""
                    val msg = BlockClipBundle.message(
                        "notification.relay.sent",
                        launchHint,
                        r.title ?: "${project.name}_stack",
                        r.fileCount ?: entries.size
                    )
                    BlockClipActionSupport.notify(project, msg, NotificationType.INFORMATION)
                } else {
                    val fallbackBtn = NotificationAction.createSimpleExpiring(
                        BlockClipBundle.message("notification.relay.fallback.copy")
                    ) {
                        ActionManager.getInstance()
                            .getAction("com.symudo.blockclip.CopyStackAsArchiveAction")
                            ?.actionPerformed(e)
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
