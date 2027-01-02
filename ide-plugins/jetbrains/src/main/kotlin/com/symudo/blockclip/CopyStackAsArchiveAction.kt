package com.symudo.blockclip

import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.ide.CopyPasteManager
import com.intellij.openapi.progress.ProcessCanceledException
import com.intellij.openapi.progress.ProgressIndicator
import com.intellij.openapi.progress.ProgressManager
import com.intellij.openapi.progress.Task
import com.intellij.openapi.project.DumbAware
import com.intellij.openapi.project.Project
import java.awt.datatransfer.StringSelection

class CopyStackAsArchiveAction : AnAction(), DumbAware {

    override fun getActionUpdateThread(): ActionUpdateThread = ActionUpdateThread.BGT

    override fun update(e: AnActionEvent) {
        val project = e.project
        val count = if (project != null && !project.isDisposed) ClipStackService.getInstance(project).count() else 0
        e.presentation.text = if (count > 0) {
            BlockClipBundle.message("action.CopyStackAsArchive.count.text", count)
        } else {
            BlockClipBundle.message("action.CopyStackAsArchive.text")
        }
        e.presentation.isEnabledAndVisible = true
    }

    override fun actionPerformed(e: AnActionEvent) {
        val project = e.project ?: return
        executeCopyStackAsArchive(project)
    }

    companion object {
        fun executeCopyStackAsArchive(project: Project) {
            if (project.isDisposed) return
            val items = ClipStackService.getInstance(project).getItems()
            if (items.isEmpty()) {
                BlockClipActionSupport.notify(project, BlockClipBundle.message("notification.stack.empty"), NotificationType.WARNING)
                return
            }
            copyStackAsArchive(project, items)
        }

        fun copyStackAsArchive(project: Project, items: List<ClipItem>) {
            if (project.isDisposed) return
            if (items.isEmpty()) {
                BlockClipActionSupport.notify(project, BlockClipBundle.message("notification.stack.empty"), NotificationType.WARNING)
                return
            }

            ProgressManager.getInstance().run(object : Task.Backgroundable(
                project,
                BlockClipBundle.message("progress.copying.stack"),
                true
            ) {
                override fun run(indicator: ProgressIndicator) {
                    indicator.isIndeterminate = true
                    try {
                        val maxSizeMB = BlockClipSettings.getCurrentMaxSizeMB()
                        val enforceLimit = maxSizeMB > 0
                        val maxArchiveBytes = if (enforceLimit) maxSizeMB.toLong() * 1024L * 1024L else Long.MAX_VALUE
                        val rawScanLimit = if (enforceLimit) maxArchiveBytes.coerceAtMost(Long.MAX_VALUE / 4) * 4 else Long.MAX_VALUE

                        val buildResult = StackEntryBuilder.buildEntries(
                            items = items,
                            rawScanLimit = rawScanLimit,
                            enforceLimit = enforceLimit,
                            onItem = { indicator.checkCanceled() }
                        )
                        if (buildResult.sizeLimitExceeded) {
                            BlockClipActionSupport.notify(
                                project,
                                BlockClipBundle.message("notification.error.too.large", maxSizeMB),
                                NotificationType.WARNING
                            )
                            return
                        }

                        val entries = StackEntryBuilder.toArchivePackEntries(buildResult.entries)

                        if (entries.isEmpty()) {
                            BlockClipActionSupport.notify(
                                project,
                                BlockClipBundle.message("notification.stack.no.readable"),
                                NotificationType.WARNING
                            )
                            return
                        }

                        val output = ArchiveEnvelopePacker.packToEnvelope(entries, "${project.name}_stack.zip") {
                            indicator.checkCanceled()
                        }
                        if (enforceLimit && output.zipBytes.size.toLong() > maxArchiveBytes) {
                            BlockClipActionSupport.notify(
                                project,
                                BlockClipBundle.message("notification.error.too.large", maxSizeMB),
                                NotificationType.WARNING
                            )
                            return
                        }
                        if (project.isDisposed) return
                        CopyPasteManager.getInstance().setContents(StringSelection(output.envelopeText))

                        val formattedSize = ArchiveEnvelopePacker.formatBytes(output.zipBytes.size.toLong())
                        val successMsg = if (output.mediaCount > 0) {
                            BlockClipBundle.message(
                                "notification.stack.archive.copied.media",
                                output.archiveName,
                                output.fileCount,
                                output.mediaCount,
                                formattedSize
                            )
                        } else {
                            BlockClipBundle.message(
                                "notification.stack.archive.copied",
                                output.archiveName,
                                output.fileCount,
                                formattedSize
                            )
                        }
                        BlockClipActionSupport.notify(
                            project,
                            successMsg,
                            NotificationType.INFORMATION,
                            BlockClipActionSupport.createClearStackNotificationAction(project)
                        )
                    } catch (ex: Exception) {
                        if (ex is ProcessCanceledException) throw ex
                        BlockClipActionSupport.notify(
                            project,
                            BlockClipBundle.message("notification.stack.archive.error", ex.message ?: "Unknown error"),
                            NotificationType.ERROR
                        )
                    }
                }
            })
        }
    }
}
