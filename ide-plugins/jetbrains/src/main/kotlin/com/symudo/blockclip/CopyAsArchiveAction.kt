package com.symudo.blockclip

import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.actionSystem.CommonDataKeys
import com.intellij.openapi.application.ReadAction
import com.intellij.openapi.fileEditor.FileDocumentManager
import com.intellij.openapi.ide.CopyPasteManager
import com.intellij.openapi.progress.ProcessCanceledException
import com.intellij.openapi.progress.ProgressIndicator
import com.intellij.openapi.progress.ProgressManager
import com.intellij.openapi.progress.Task
import com.intellij.openapi.project.DumbAware
import com.intellij.openapi.project.Project
import com.intellij.openapi.vfs.VirtualFile
import java.awt.datatransfer.StringSelection
import java.io.File
import java.nio.charset.StandardCharsets

class CopyAsArchiveAction : AnAction(), DumbAware {

    override fun getActionUpdateThread(): ActionUpdateThread = ActionUpdateThread.BGT

    override fun update(e: AnActionEvent) {
        val targets = resolveTargets(e)
        e.presentation.isEnabledAndVisible = targets.isNotEmpty()
        e.presentation.text = BlockClipBundle.message("action.CopyAsArchive.text")
        e.presentation.description = BlockClipBundle.message("action.CopyAsArchive.description")
    }

    override fun actionPerformed(e: AnActionEvent) {
        val project = e.project
        val targets = resolveTargets(e)
        if (targets.isEmpty()) {
            notify(project, BlockClipBundle.message("notification.error.no.path"), NotificationType.WARNING)
            return
        }

        val archiveBase = if (targets.size == 1) {
            targets[0].nameWithoutExtension.ifEmpty { targets[0].name }
        } else {
            project?.name ?: "cliprelay_archive"
        }

        ProgressManager.getInstance().run(object : Task.Backgroundable(
            project,
            BlockClipBundle.message("progress.copying.archive", archiveBase),
            true
        ) {
            override fun run(indicator: ProgressIndicator) {
                indicator.isIndeterminate = true
                try {
                    val projectBaseDir = project?.basePath?.let { File(it) }
                    val collected = LinkedHashMap<String, VirtualFile>()
                    for (vf in targets) {
                        indicator.checkCanceled()
                        if (vf.isDirectory) {
                            val subFiles = GitIgnoreFilter.collectAllFiles(vf, projectBaseDir, indicator, project)
                            for (f in subFiles) {
                                collected.putIfAbsent(f.path, f)
                            }
                        } else if (vf.isValid) {
                            collected.putIfAbsent(vf.path, vf)
                        }
                    }

                    if (collected.isEmpty()) {
                        notify(project, BlockClipBundle.message("notification.empty.folder"), NotificationType.WARNING)
                        return
                    }

                    val maxSizeMB = BlockClipSettings.getCurrentMaxSizeMB().let { if (it <= 0) 50 else it }
                    val maxBytes = maxSizeMB.toLong() * 1024L * 1024L
                    var runningBytes = 0L
                    val entries = mutableListOf<ArchivePackEntry>()

                    for (vf in collected.values) {
                        indicator.checkCanceled()
                        val relPath = MarkdownFormatter.getRelativePath(vf, project)
                        val estimatedSize = estimateBytesSizeDirtyFirst(vf)
                        if (estimatedSize > maxBytes - runningBytes) {
                            notify(
                                project,
                                BlockClipBundle.message("notification.error.too.large", maxSizeMB),
                                NotificationType.WARNING
                            )
                            return
                        }
                        val bytes = readBytesDirtyFirst(vf) ?: continue
                        runningBytes += bytes.size
                        if (runningBytes > maxBytes) {
                            notify(
                                project,
                                BlockClipBundle.message("notification.error.too.large", maxSizeMB),
                                NotificationType.WARNING
                            )
                            return
                        }
                        entries.add(ArchivePackEntry(relPath, bytes))
                    }

                    if (entries.isEmpty()) {
                        notify(project, BlockClipBundle.message("notification.empty.folder"), NotificationType.WARNING)
                        return
                    }

                    val output = ArchiveEnvelopePacker.packToEnvelope(entries, "$archiveBase.zip")
                    if (project != null && project.isDisposed) return
                    CopyPasteManager.getInstance().setContents(StringSelection(output.envelopeText))

                    val mediaSuffix = if (output.mediaCount > 0) " (含 ${output.mediaCount} 媒体/非文本)" else ""
                    notify(
                        project,
                        "✅ 已复制完整归档 ${output.archiveName}：${output.fileCount} 文件$mediaSuffix · ZIP ${ArchiveEnvelopePacker.formatBytes(output.zipBytes.size.toLong())}",
                        NotificationType.INFORMATION
                    )
                } catch (ex: Exception) {
                    if (ex is ProcessCanceledException) throw ex
                    notify(project, "ClipRelay 打包失败: ${ex.message ?: "Unknown error"}", NotificationType.ERROR)
                }
            }
        })
    }

    private fun resolveTargets(e: AnActionEvent): List<VirtualFile> {
        val multi = e.getData(CommonDataKeys.VIRTUAL_FILE_ARRAY)
        if (!multi.isNullOrEmpty()) return multi.toList()
        val single = e.getData(CommonDataKeys.VIRTUAL_FILE)
        if (single != null) return listOf(single)
        return emptyList()
    }

    companion object {
        fun estimateBytesSizeDirtyFirst(vf: VirtualFile): Long {
            val cached = ReadAction.compute<Long?, Throwable> {
                if (!vf.isValid || vf.isDirectory) return@compute null
                val doc = FileDocumentManager.getInstance().getCachedDocument(vf)
                if (doc != null) {
                    doc.text.toByteArray(StandardCharsets.UTF_8).size.toLong()
                } else {
                    vf.length
                }
            }
            return cached ?: 0L
        }

        fun readBytesDirtyFirst(vf: VirtualFile): ByteArray? {
            return ReadAction.compute<ByteArray?, Exception> {
                if (!vf.isValid || vf.isDirectory) return@compute null
                val doc = FileDocumentManager.getInstance().getCachedDocument(vf)
                if (doc != null) {
                    return@compute doc.text.toByteArray(StandardCharsets.UTF_8)
                }
                vf.contentsToByteArray()
            }
        }

        fun notify(project: Project?, message: String, type: NotificationType) {
            if (project != null && project.isDisposed) return
            NotificationGroupManager.getInstance()
                .getNotificationGroup("BlockClip Notification")
                .createNotification(message, type)
                .notify(project)
        }
    }
}
