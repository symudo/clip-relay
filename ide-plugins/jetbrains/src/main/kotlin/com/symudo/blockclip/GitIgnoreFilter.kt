package com.symudo.blockclip

import com.intellij.openapi.application.ApplicationManager
import com.intellij.openapi.application.ReadAction
import com.intellij.openapi.fileTypes.FileTypeManager
import com.intellij.openapi.progress.ProcessCanceledException
import com.intellij.openapi.progress.ProgressIndicator
import com.intellij.openapi.project.Project
import com.intellij.openapi.roots.ProjectFileIndex
import com.intellij.openapi.vfs.VFileProperty
import com.intellij.openapi.vfs.VirtualFile
import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.nio.file.Path

class GitIgnoreFilter(private val rootDir: File, includeDefaults: Boolean = true) {

    private val defaultIgnoredNames = setOf(
        ".git",
        "node_modules",
        "dist",
        "build",
        "out",
        "coverage",
        ".idea",
        ".vscode",
        "package-lock.json",
        "yarn.lock",
        "pnpm-lock.yaml",
        "bun.lockb",
        ".DS_Store"
    )

    private val patterns = mutableListOf<GitIgnoreRule>()

    data class GitIgnoreRule(
        val regex: Regex,
        val isDirectoryOnly: Boolean,
        val isNegation: Boolean
    )

    init {
        if (includeDefaults) {
            for (name in defaultIgnoredNames) {
                addRule(name)
            }
        }
    }

    fun loadGitIgnore(file: File): Boolean {
        if (!file.exists() || !file.isFile) return false
        var loadedAny = false
        try {
            file.forEachLine { rawLine ->
                val line = rawLine.trimStart('\uFEFF').trim()
                if (line.isNotEmpty() && !line.startsWith("#")) {
                    addRule(line)
                    loadedAny = true
                }
            }
        } catch (_: IOException) {
            return loadedAny
        }
        return loadedAny
    }

    private fun addRule(rawRule: String) {
        var pattern = rawRule.replace('\\', '/')
        val isNegation = pattern.startsWith("!")
        if (isNegation) {
            pattern = pattern.substring(1).trim()
        }
        val isDirectoryOnly = pattern.endsWith("/")
        if (isDirectoryOnly) {
            pattern = pattern.removeSuffix("/")
        }
        if (pattern.isEmpty()) return

        val regexStr = wildcardToRegex(pattern)
        try {
            patterns.add(GitIgnoreRule(Regex(regexStr), isDirectoryOnly, isNegation))
        } catch (_: Exception) {
        }
    }

    private fun wildcardToRegex(pattern: String): String {
        val sb = StringBuilder()
        val startsWithSlash = pattern.startsWith("/")
        val cleanPattern = if (startsWithSlash) pattern.substring(1) else pattern
        val hasInternalSlash = cleanPattern.contains('/')

        // gitignore 规范：含斜杠（除尾部斜杠外）的模式锚定在当前 .gitignore 所在目录根
        if (startsWithSlash || hasInternalSlash) {
            sb.append("^")
        } else {
            sb.append("(^|/)")
        }

        var i = 0
        while (i < cleanPattern.length) {
            val c = cleanPattern[i]
            when (c) {
                '*' -> {
                    if (i + 1 < cleanPattern.length && cleanPattern[i + 1] == '*') {
                        if (i + 2 < cleanPattern.length && cleanPattern[i + 2] == '/') {
                            // **/ 同时匹配根目录（零层目录）与任意深层目录
                            sb.append("(?:.*/)?")
                            i += 2
                        } else {
                            sb.append(".*")
                            i++
                        }
                    } else {
                        sb.append("[^/]*")
                    }
                }
                '?' -> sb.append("[^/]")
                '.', '(', ')', '+', '|', '^', '$', '@', '%', '{', '}', '[', ']', '\\' -> {
                    sb.append('\\').append(c)
                }
                else -> sb.append(c)
            }
            i++
        }
        sb.append("($|/)")
        return sb.toString()
    }

    fun evaluatePath(relativePath: String, isDirectory: Boolean, initialIgnored: Boolean = false): Boolean {
        val normalized = relativePath.replace('\\', '/').trimStart('/')
        if (normalized.isEmpty()) return initialIgnored
        if (!isDirectory && MarkdownFormatter.isSensitiveFile(normalized)) {
            return true
        }
        var ignored = initialIgnored
        for (rule in patterns) {
            if (rule.isDirectoryOnly && !isDirectory) {
                // 目录规则（如 build/）同样忽略其内部文件（如 build/a.js），但不忽略同名普通文件（如 build）
                val match = rule.regex.find(normalized)
                if (match != null && match.value.endsWith("/")) {
                    ignored = !rule.isNegation
                }
                continue
            }
            if (rule.regex.containsMatchIn(normalized)) {
                ignored = !rule.isNegation
            }
        }
        return ignored
    }

    fun isIgnoredPath(relativePath: String, isDirectory: Boolean): Boolean {
        return evaluatePath(relativePath, isDirectory, initialIgnored = false)
    }

    fun evaluate(virtualFile: VirtualFile, initialIgnored: Boolean): Boolean {
        val rawRoot = rootDir.path.replace('\\', '/').trimEnd('/')
        val rawFile = virtualFile.path.replace('\\', '/')
        val rootNorm = MarkdownFormatter.normalizePathKey(rawRoot)
        val fileNorm = MarkdownFormatter.normalizePathKey(rawFile)
        val relativePath = if (fileNorm.startsWith("$rootNorm/") && rawFile.length > rawRoot.length) {
            rawFile.substring(rawRoot.length + 1)
        } else {
            return initialIgnored
        }
        return evaluatePath(relativePath, virtualFile.isDirectory, initialIgnored)
    }

    fun isIgnored(virtualFile: VirtualFile): Boolean {
        return evaluate(virtualFile, initialIgnored = false)
    }

    companion object {
        private fun isProjectExcluded(file: VirtualFile, project: Project?): Boolean {
            if (ApplicationManager.getApplication() == null || project == null || project.isDisposed) {
                return false
            }
            return try {
                ReadAction.compute<Boolean, Throwable> {
                    file.isValid && ProjectFileIndex.getInstance(project).isExcluded(file)
                }
            } catch (ex: Exception) {
                if (ex is ProcessCanceledException) throw ex
                false
            }
        }

        private fun isHiddenOrExcludedInIde(
            child: VirtualFile,
            project: Project?,
            skipProjectExcluded: Boolean
        ): Boolean {
            if (ApplicationManager.getApplication() == null) return false
            return try {
                ReadAction.compute<Boolean, Throwable> {
                    if (!child.isValid) return@compute true
                    if (FileTypeManager.getInstance().isFileIgnored(child)) return@compute true
                    if (project != null && !project.isDisposed) {
                        val fileIndex = ProjectFileIndex.getInstance(project)
                        if (fileIndex.isUnderIgnored(child)) {
                            return@compute true
                        }
                        if (skipProjectExcluded && fileIndex.isExcluded(child)) {
                            return@compute true
                        }
                    }
                    false
                }
            } catch (ex: Exception) {
                if (ex is ProcessCanceledException) throw ex
                false
            }
        }

        /**
         * 按标准化路径保序去重（默认在 Windows 下大小写不敏感、Unix 下敏感），保留首次出现的条目。
         */
        fun deduplicateFiles(
            files: List<VirtualFile>,
            caseInsensitive: Boolean? = null
        ): List<VirtualFile> {
            val uniqueByPath = LinkedHashMap<String, VirtualFile>(files.size)
            for (file in files) {
                val key = if (caseInsensitive != null) {
                    MarkdownFormatter.normalizePathKey(file.path, caseInsensitive)
                } else {
                    MarkdownFormatter.normalizePathKey(file.path)
                }
                uniqueByPath.putIfAbsent(key, file)
            }
            return uniqueByPath.values.toList()
        }

        /**
         * 从混合目标（多个文件夹、普通文件或父子目录重叠）中递归收集文件并按标准化路径保序去重：
         * - 显式选中的普通文件直接保留；
         * - 选中的文件夹通过 collectAllFiles 递归扫描并应用忽略/敏感/排除规则；
         * - 跨多个目录共享累计发现文件数，实时更新进度并支持随时取消。
         */
        fun collectFilesFromTargets(
            targets: List<VirtualFile>,
            projectBaseDir: File?,
            indicator: ProgressIndicator? = null,
            project: Project? = null
        ): List<VirtualFile> {
            val uniqueByPath = LinkedHashMap<String, VirtualFile>()
            var lastReportedCount = 0
            val reportFound: (Int) -> Unit = { totalFound ->
                if (indicator != null && (totalFound == 1 || totalFound - lastReportedCount >= 20)) {
                    lastReportedCount = totalFound
                    indicator.text2 = if (ApplicationManager.getApplication() != null) {
                        BlockClipBundle.message("progress.scanning.count", totalFound)
                    } else {
                        "Scanning ($totalFound)..."
                    }
                }
            }

            for (entry in targets) {
                indicator?.checkCanceled()
                if (!entry.isValid) continue
                if (entry.isDirectory) {
                    collectAllFilesInternal(
                        folder = entry,
                        projectBaseDir = projectBaseDir,
                        indicator = indicator,
                        project = project,
                        onFileFound = { child ->
                            val key = MarkdownFormatter.normalizePathKey(child.path)
                            if (!uniqueByPath.containsKey(key)) {
                                uniqueByPath[key] = child
                                reportFound(uniqueByPath.size)
                            }
                        }
                    )
                } else {
                    val key = MarkdownFormatter.normalizePathKey(entry.path)
                    if (uniqueByPath.putIfAbsent(key, entry) == null) {
                        reportFound(uniqueByPath.size)
                    }
                }
            }

            return uniqueByPath.values.toList()
        }

        fun collectAllFiles(
            folder: VirtualFile,
            projectBaseDir: File?,
            indicator: ProgressIndicator? = null,
            project: Project? = null
        ): List<VirtualFile> {
            return collectAllFilesInternal(folder, projectBaseDir, indicator, project, onFileFound = null)
        }

        private fun isSymbolicLink(file: VirtualFile): Boolean {
            if (file.`is`(VFileProperty.SYMLINK)) {
                return true
            }
            return try {
                Files.isSymbolicLink(Path.of(file.path))
            } catch (_: Exception) {
                false
            }
        }

        private fun collectAllFilesInternal(
            folder: VirtualFile,
            projectBaseDir: File?,
            indicator: ProgressIndicator?,
            project: Project?,
            onFileFound: ((VirtualFile) -> Unit)?
        ): List<VirtualFile> {
            val folderFile = File(folder.path)
            val filters = mutableListOf<GitIgnoreFilter>()

            // 1. 构建多层级过滤器链：仅当 folder 位于 projectBaseDir 之下时以项目根为起点，
            //    外部附加模块/目录则以 folder 自身为根，确保默认忽略规则与 .git/info/exclude 生效
            val rawRoot = projectBaseDir?.path?.replace('\\', '/')?.trimEnd('/')
            val rawFolder = folderFile.path.replace('\\', '/').trimEnd('/')
            val rootNorm = rawRoot?.let { MarkdownFormatter.normalizePathKey(it) }
            val folderNorm = MarkdownFormatter.normalizePathKey(rawFolder)
            val isProjectRoot = rootNorm != null && folderNorm == rootNorm
            if (!isProjectRoot && isSymbolicLink(folder)) {
                return emptyList()
            }
            val isUnderProjectBase = projectBaseDir != null && projectBaseDir.exists() && rootNorm != null &&
                (folderNorm == rootNorm || folderNorm.startsWith("$rootNorm/"))

            if (isUnderProjectBase) {
                val rootFilter = GitIgnoreFilter(projectBaseDir!!, includeDefaults = true)
                // Git 规范：.git/info/exclude 优先级高于仓库根 .gitignore，应后加载以允许覆盖
                rootFilter.loadGitIgnore(File(projectBaseDir, ".gitignore"))
                rootFilter.loadGitIgnore(File(projectBaseDir, ".git/info/exclude"))
                filters.add(rootFilter)

                if (folderNorm.startsWith("$rootNorm/") && rawRoot != null && rawFolder.length > rawRoot.length) {
                    val relParts = rawFolder
                        .substring(rawRoot.length + 1)
                        .split('/')
                        .filter { it.isNotEmpty() }
                    var cur = projectBaseDir
                    for (part in relParts) {
                        cur = File(cur, part)
                        val giFile = File(cur, ".gitignore")
                        if (giFile.exists() && giFile.isFile) {
                            val midFilter = GitIgnoreFilter(cur, includeDefaults = false)
                            if (midFilter.loadGitIgnore(giFile)) {
                                filters.add(midFilter)
                            }
                        }
                    }

                    // 若用户主动复制一个自身已被父级规则/默认规则忽略的目录（如 dist / build / .vscode），
                    // 改为以该目录为根应用忽略规则，避免因目录名命中父级规则而将其内部文件全部过滤为空（与 VS Code 对齐）
                    val folderIgnoredByParent = filters.fold(false) { ignored, filter ->
                        filter.evaluate(folder, ignored)
                    }
                    if (folderIgnoredByParent) {
                        filters.clear()
                        val localFilter = GitIgnoreFilter(folderFile, includeDefaults = true)
                        localFilter.loadGitIgnore(File(folderFile, ".gitignore"))
                        localFilter.loadGitIgnore(File(folderFile, ".git/info/exclude"))
                        filters.add(localFilter)
                    }
                }
            } else {
                val localFilter = GitIgnoreFilter(folderFile, includeDefaults = true)
                localFilter.loadGitIgnore(File(folderFile, ".gitignore"))
                localFilter.loadGitIgnore(File(folderFile, ".git/info/exclude"))
                filters.add(localFilter)
            }

            // 若用户主动右键复制了一个本身被标为 Excluded 的目录，则不再因父级排除状态将其子文件过滤为空
            val skipProjectExcluded = !isProjectExcluded(folder, project)
            val result = mutableListOf<VirtualFile>()
            val visitedDirs = mutableSetOf<String>()
            traverse(folder, filters, result, visitedDirs, indicator, project, skipProjectExcluded, onFileFound)
            return result
        }

        private fun traverse(
            dir: VirtualFile,
            filters: List<GitIgnoreFilter>,
            result: MutableList<VirtualFile>,
            visitedDirs: MutableSet<String>,
            indicator: ProgressIndicator?,
            project: Project?,
            skipProjectExcluded: Boolean,
            onFileFound: ((VirtualFile) -> Unit)?
        ) {
            indicator?.checkCanceled()
            if (!dir.isValid) return
            val canonicalKey = try {
                MarkdownFormatter.normalizePathKey(File(dir.path).canonicalPath)
            } catch (_: Exception) {
                MarkdownFormatter.normalizePathKey(dir.path)
            }
            if (!visitedDirs.add(canonicalKey)) {
                return
            }

            // 动态加载子目录自身的 .gitignore
            val dirFile = File(dir.path)
            val localGi = File(dirFile, ".gitignore")
            val activeFilters = if (localGi.exists() && localGi.isFile &&
                filters.none { MarkdownFormatter.normalizePathKey(it.rootDir.path) == MarkdownFormatter.normalizePathKey(dirFile.path) }
            ) {
                val subFilter = GitIgnoreFilter(dirFile, includeDefaults = false)
                if (subFilter.loadGitIgnore(localGi)) filters + subFilter else filters
            } else {
                filters
            }

            val children = dir.children ?: return
            for (child in children) {
                indicator?.checkCanceled()
                if (!child.isValid) continue
                if (isSymbolicLink(child)) continue
                // 敏感文件属于安全红线，不可被任何子目录 .gitignore 的 ! 规则反选放行
                if (!child.isDirectory && MarkdownFormatter.isSensitiveFile(child.name)) {
                    continue
                }
                // 尊重 IDE 目录树中的忽略与排除目录（例如插件生成并隐藏的数据/日志目录）
                if (isHiddenOrExcludedInIde(child, project, skipProjectExcluded)) {
                    continue
                }
                // 从外到内链式评估多层 .gitignore，使子目录反选规则（!pattern）能够覆盖父级忽略规则
                val isIgnored = activeFilters.fold(false) { ignored, filter ->
                    filter.evaluate(child, ignored)
                }
                if (isIgnored) {
                    continue
                }
                if (child.isDirectory) {
                    traverse(child, activeFilters, result, visitedDirs, indicator, project, skipProjectExcluded, onFileFound)
                } else {
                    result.add(child)
                    if (onFileFound != null) {
                        onFileFound(child)
                    } else if (indicator != null && (result.size == 1 || result.size % 20 == 0)) {
                        indicator.text2 = if (ApplicationManager.getApplication() != null) {
                            BlockClipBundle.message("progress.scanning.count", result.size)
                        } else {
                            "Scanning (${result.size})..."
                        }
                    }
                }
            }
        }
    }
}
