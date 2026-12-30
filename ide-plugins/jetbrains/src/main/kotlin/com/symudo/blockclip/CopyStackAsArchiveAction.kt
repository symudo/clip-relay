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
import java.awt.datatransfer.StringSelection
import java.nio.charset.StandardCharsets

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
        val stackService = ClipStackService.getInstance(project)
        val items = stackService.getItems()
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
                    var runningBytes = 0L

                    val wholeFiles = LinkedHashMap<String, ByteArray>()
                    val snippets = LinkedHashMap<String, MutableList<String>>()

                    for (item in items) {
                        indicator.checkCanceled()
                        val rel = ArchiveEnvelopePacker.normalizeRelativePath(item.relativePath)
                        if (rel.isEmpty()) continue
                        if (item.isSnippet && item.snippetContent != null) {
                            val header = item.lineRange?.let { formatSnippetHeader(rel, it) } ?: ""
                            val body = "$header${item.snippetContent}"
                            runningBytes += body.toByteArray(StandardCharsets.UTF_8).size
                            snippets.getOrPut(rel) { mutableListOf() }.add(body)
                        } else {
                            val prevSize = wholeFiles[rel]?.size?.toLong() ?: 0L
                            val effectiveRunning = runningBytes - prevSize
                            val remaining = if (enforceLimit) (rawScanLimit - effectiveRunning).coerceAtLeast(0L) else Long.MAX_VALUE
                            val bytes = CopyAsArchiveAction.readBytesDirtyFirst(item.file, remaining)
                            if (bytes === CopyAsArchiveAction.SIZE_LIMIT_EXCEEDED) {
                                BlockClipActionSupport.notify(
                                    project,
                                    BlockClipBundle.message("notification.error.too.large", maxSizeMB),
                                    NotificationType.WARNING
                                )
                                return
                            }
                            if (bytes == null) continue
                            runningBytes = effectiveRunning + bytes.size
                            wholeFiles[rel] = bytes
                        }
                        if (enforceLimit && runningBytes > rawScanLimit) {
                            BlockClipActionSupport.notify(
                                project,
                                BlockClipBundle.message("notification.error.too.large", maxSizeMB),
                                NotificationType.WARNING
                            )
                            return
                        }
                    }

                    val entries = mutableListOf<ArchivePackEntry>()
                    for ((rel, bytes) in wholeFiles) {
                        entries.add(ArchivePackEntry(rel, bytes))
                    }
                    for ((rel, parts) in snippets) {
                        if (!wholeFiles.containsKey(rel)) {
                            entries.add(ArchivePackEntry(rel, parts.joinToString("\n\n").toByteArray(StandardCharsets.UTF_8)))
                        }
                    }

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
                    BlockClipActionSupport.notify(project, successMsg, NotificationType.INFORMATION)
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

    private fun formatSnippetHeader(relPath: String, lineRange: String): String {
        val ext = relPath.substringAfterLast('/').substringAfterLast('.', "").lowercase()
        return when (ext) {
            "json" -> ""
            "py", "sh", "bash", "zsh", "yml", "yaml", "toml", "rb", "pl", "r", "ps1", "dockerfile", "ini", "cfg" ->
                "# Snippet ($lineRange)\n"
            "html", "htm", "xml", "svg", "vue", "svelte", "md" ->
                "<!-- Snippet ($lineRange) -->\n"
            "sql", "lua", "hs" ->
                "-- Snippet ($lineRange)\n"
            "css", "less" ->
                "/* Snippet ($lineRange) */\n"
            else ->
                "// Snippet ($lineRange)\n"
        }
    }
}
