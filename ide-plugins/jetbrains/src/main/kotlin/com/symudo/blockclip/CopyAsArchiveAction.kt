package com.symudo.blockclip

import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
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
        val targets = BlockClipActionSupport.getTargetEntries(e, requireValid = false, includeEditorFallback = false)
        e.presentation.isEnabledAndVisible = targets.isNotEmpty()
        e.presentation.text = BlockClipBundle.message("action.CopyAsArchive.text")
        e.presentation.description = BlockClipBundle.message("action.CopyAsArchive.description")
    }

    override fun actionPerformed(e: AnActionEvent) {
        val project = e.project
        val targets = BlockClipActionSupport.getTargetEntries(e, requireValid = false, includeEditorFallback = false)
        if (targets.isEmpty()) {
            BlockClipActionSupport.notify(project, BlockClipBundle.message("notification.error.no.path"), NotificationType.WARNING)
            return
        }
        copyTargetsAsArchive(project, targets)
    }

    companion object {
        internal val SIZE_LIMIT_EXCEEDED = ByteArray(0)

        fun copyTargetsAsArchive(project: Project?, targets: List<VirtualFile>) {
            if (project != null && project.isDisposed) return
            if (targets.isEmpty()) {
                BlockClipActionSupport.notify(project, BlockClipBundle.message("notification.error.no.path"), NotificationType.WARNING)
                return
            }

            val archiveBase = if (targets.size == 1) {
                if (targets[0].isDirectory) {
                    targets[0].name
                } else {
                    targets[0].nameWithoutExtension.ifEmpty { targets[0].name }
                }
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
                        val collected = GitIgnoreFilter.collectFilesFromTargets(
                            targets,
                            projectBaseDir,
                            indicator,
                            project
                        )

                        if (collected.isEmpty()) {
                            BlockClipActionSupport.notify(project, BlockClipBundle.message("notification.empty.folder"), NotificationType.WARNING)
                            return
                        }

                        val maxSizeMB = BlockClipSettings.getCurrentMaxSizeMB()
                        val enforceLimit = maxSizeMB > 0
                        val maxArchiveBytes = if (enforceLimit) maxSizeMB.toLong() * 1024L * 1024L else Long.MAX_VALUE
                        // Allow up to 4x raw bytes during filtered scan (code compresses ~75-85%), enforce exact cap on packed ZIP
                        val rawScanLimit = if (enforceLimit) maxArchiveBytes.coerceAtMost(Long.MAX_VALUE / 4) * 4 else Long.MAX_VALUE
                        var runningBytes = 0L
                        val entries = mutableListOf<ArchivePackEntry>()

                        val fallbackRoots = targets.mapNotNull { target ->
                            if (target.isDirectory) target else target.parent
                        }

                        for (vf in collected) {
                            indicator.checkCanceled()
                            val relPath = resolveArchiveRelativePath(vf, project, fallbackRoots)
                            val remaining = if (enforceLimit) (rawScanLimit - runningBytes).coerceAtLeast(0L) else Long.MAX_VALUE
                            val bytes = readBytesDirtyFirst(vf, remaining)
                            if (bytes === SIZE_LIMIT_EXCEEDED) {
                                BlockClipActionSupport.notify(
                                    project,
                                    BlockClipBundle.message("notification.error.too.large", maxSizeMB),
                                    NotificationType.WARNING
                                )
                                return
                            }
                            if (bytes == null) continue
                            runningBytes += bytes.size
                            if (enforceLimit && runningBytes > rawScanLimit) {
                                BlockClipActionSupport.notify(
                                    project,
                                    BlockClipBundle.message("notification.error.too.large", maxSizeMB),
                                    NotificationType.WARNING
                                )
                                return
                            }
                            entries.add(ArchivePackEntry(relPath, bytes))
                        }

                        if (entries.isEmpty()) {
                            BlockClipActionSupport.notify(project, BlockClipBundle.message("notification.empty.folder"), NotificationType.WARNING)
                            return
                        }

                        val output = ArchiveEnvelopePacker.packToEnvelope(entries, "$archiveBase.zip") {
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
                        if (project != null && project.isDisposed) return
                        CopyPasteManager.getInstance().setContents(StringSelection(output.envelopeText))

                        val formattedSize = ArchiveEnvelopePacker.formatBytes(output.zipBytes.size.toLong())
                        val successMsg = if (output.mediaCount > 0) {
                            BlockClipBundle.message(
                                "notification.archive.copied.media",
                                output.archiveName,
                                output.fileCount,
                                output.mediaCount,
                                formattedSize
                            )
                        } else {
                            BlockClipBundle.message(
                                "notification.archive.copied",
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
                            BlockClipBundle.message("notification.archive.error", ex.message ?: "Unknown error"),
                            NotificationType.ERROR
                        )
                    }
                }
            })
        }

        /**
         * Resolves a lossless relative path inside the archive:
         * 1) Under `project.basePath` -> project-relative path;
         * 2) Outside `project.basePath` (external/attached directory) -> relative to selected root folder
         *    so subdirectory hierarchies are preserved and sibling files with identical names never collide.
         */
        fun resolveArchiveRelativePath(
            vf: VirtualFile,
            project: Project?,
            fallbackRoots: List<VirtualFile>
        ): String {
            val basePath = project?.basePath
            if (basePath != null) {
                val rawBase = basePath.replace('\\', '/').trimEnd('/')
                val rawFile = vf.path.replace('\\', '/')
                if (rawFile.startsWith("$rawBase/", ignoreCase = true) && rawFile.length > rawBase.length + 1) {
                    return rawFile.substring(rawBase.length + 1)
                }
            }
            val rawFile = vf.path.replace('\\', '/')
            for (root in fallbackRoots) {
                val rawRoot = root.path.replace('\\', '/').trimEnd('/')
                if (rawFile.startsWith("$rawRoot/", ignoreCase = true) && rawFile.length > rawRoot.length + 1) {
                    val inside = rawFile.substring(rawRoot.length + 1)
                    return if (fallbackRoots.size > 1 && root.name.isNotEmpty()) {
                        "${root.name}/$inside"
                    } else {
                        inside
                    }
                }
            }
            return vf.name
        }

        /**
         * Reads file bytes preferring an UNSAVED editor Document (skipping partial previews of large files),
         * while keeping disk I/O (`vf.contentsToByteArray()`) OUTSIDE the IntelliJ global ReadAction so
         * editor typing / write actions are never blocked and untouched files keep original encoding/BOM/CRLF.
         */
        fun readBytesDirtyFirst(vf: VirtualFile, remainingBytes: Long = Long.MAX_VALUE): ByteArray? {
            val unsaved = ReadAction.compute<Pair<String, java.nio.charset.Charset>?, Throwable> {
                if (!vf.isValid || vf.isDirectory) return@compute null
                val fdm = FileDocumentManager.getInstance()
                val doc = fdm.getCachedDocument(vf)
                if (doc != null && fdm.isDocumentUnsaved(doc) && !fdm.isPartialPreviewOfALargeFile(doc)) {
                    val sep = vf.detectedLineSeparator
                    val text = if (!sep.isNullOrEmpty() && sep != "\n") {
                        doc.text.replace("\n", sep)
                    } else {
                        doc.text
                    }
                    Pair(text, vf.charset)
                } else {
                    null
                }
            }
            if (unsaved != null) {
                val (text, charset) = unsaved
                val bytes = try {
                    text.toByteArray(charset)
                } catch (_: Exception) {
                    text.toByteArray(StandardCharsets.UTF_8)
                }
                return if (bytes.size.toLong() > remainingBytes) SIZE_LIMIT_EXCEEDED else bytes
            }

            if (!vf.isValid || vf.isDirectory) return null
            if (vf.length > remainingBytes) return SIZE_LIMIT_EXCEEDED
            return try {
                val bytes = vf.contentsToByteArray()
                if (bytes.size.toLong() > remainingBytes) SIZE_LIMIT_EXCEEDED else bytes
            } catch (_: Exception) {
                null
            }
        }
    }
}
