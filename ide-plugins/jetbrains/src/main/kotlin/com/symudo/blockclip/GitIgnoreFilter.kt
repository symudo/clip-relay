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

    private data class GitIgnoreRule(
        val matcher: GlobMatcher,
        val isDirectoryOnly: Boolean,
        val isNegation: Boolean
    )

    private class GlobMatcher(
        private val ops: ByteArray,
        private val chars: CharArray,
        private val anchored: Boolean
    ) {
        fun matches(path: String, requireTrailingSlash: Boolean): Boolean {
            val acceptState = ops.size
            var current = BooleanArray(acceptState + 1)
            var next = BooleanArray(acceptState + 1)

            current[0] = true
            applyEpsilonClosure(current)

            val len = path.length
            for (i in 0 until len) {
                val c = path[i]
                if (c == '/' && current[acceptState]) {
                    return true
                }

                next.fill(false)
                for (s in 0 until acceptState) {
                    if (!current[s]) continue
                    when (ops[s]) {
                        OP_LITERAL -> if (c == chars[s]) next[s + 1] = true
                        OP_QUESTION -> if (c != '/') next[s + 1] = true
                        OP_SINGLE_STAR -> if (c != '/') next[s] = true
                        OP_DOUBLE_STAR -> next[s] = true
                        OP_ANY_UNTIL_SLASH -> {
                            next[s] = true
                            if (c == '/') next[s + 1] = true
                        }
                    }
                }

                if (!anchored && c == '/') {
                    next[0] = true
                }

                applyEpsilonClosure(next)

                if (anchored) {
                    var anyActive = false
                    for (s in 0..acceptState) {
                        if (next[s]) {
                            anyActive = true
                            break
                        }
                    }
                    if (!anyActive) return false
                }

                val tmp = current
                current = next
                next = tmp
            }

            return !requireTrailingSlash && current[acceptState]
        }

        private fun applyEpsilonClosure(states: BooleanArray) {
            val acceptState = ops.size
            for (s in 0 until acceptState) {
                if (!states[s]) continue
                when (ops[s]) {
                    OP_SINGLE_STAR, OP_DOUBLE_STAR -> states[s + 1] = true
                    OP_SKIP_OR_ENTER -> {
                        states[s + 1] = true
                        states[s + 2] = true
                    }
                }
            }
        }
    }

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
        var linesRead = 0
        var rulesLoaded = 0
        try {
            file.bufferedReader().use { reader ->
                while (linesRead < MAX_LINES_PER_FILE && rulesLoaded < MAX_RULES_PER_FILE) {
                    val rawLine = reader.readLine() ?: break
                    linesRead++
                    if (rawLine.length > MAX_LINE_LENGTH) continue
                    val line = rawLine.trimStart('\uFEFF').trim()
                    if (line.isNotEmpty() && !line.startsWith("#")) {
                        if (addRule(line)) {
                            rulesLoaded++
                            loadedAny = true
                        }
                    }
                }
            }
        } catch (_: IOException) {
            return loadedAny
        }
        return loadedAny
    }

    private fun addRule(rawRule: String): Boolean {
        if (rawRule.length > MAX_LINE_LENGTH) return false
        var pattern = rawRule.replace('\\', '/')
        val isNegation = pattern.startsWith("!")
        if (isNegation) {
            pattern = pattern.substring(1).trim()
        }
        val isDirectoryOnly = pattern.endsWith("/")
        if (isDirectoryOnly) {
            pattern = pattern.removeSuffix("/")
        }
        if (pattern.isEmpty() || pattern.length > MAX_PATTERN_LENGTH) return false

        val matcher = compileGlob(pattern) ?: return false
        patterns.add(GitIgnoreRule(matcher, isDirectoryOnly, isNegation))
        return true
    }

    private fun compileGlob(pattern: String): GlobMatcher? {
        val startsWithSlash = pattern.startsWith("/")
        val cleanPattern = if (startsWithSlash) pattern.substring(1) else pattern
        if (cleanPattern.isEmpty()) return null
        val hasInternalSlash = cleanPattern.contains('/')
        // gitignore 规范：含斜杠（除尾部斜杠外）的模式锚定在当前 .gitignore 所在目录根
        val anchored = startsWithSlash || hasInternalSlash

        val tokenOps = ArrayList<Byte>(cleanPattern.length)
        val tokenChars = ArrayList<Char>(cleanPattern.length)

        var i = 0
        while (i < cleanPattern.length) {
            val c = cleanPattern[i]
            when (c) {
                '*' -> {
                    if (i + 1 < cleanPattern.length && cleanPattern[i + 1] == '*') {
                        if (i + 2 < cleanPattern.length && cleanPattern[i + 2] == '/') {
                            // **/ 同时匹配根目录（零层目录）与任意深层目录；折叠连续 **/ 或 ** 后的 **/
                            val prev = tokenOps.lastOrNull()
                            if (prev != TOKEN_DOUBLE_STAR_SLASH && prev != OP_DOUBLE_STAR) {
                                tokenOps.add(TOKEN_DOUBLE_STAR_SLASH)
                                tokenChars.add('\u0000')
                            }
                            i += 2
                        } else {
                            val prev = tokenOps.lastOrNull()
                            when (prev) {
                                OP_DOUBLE_STAR -> {}
                                OP_SINGLE_STAR, TOKEN_DOUBLE_STAR_SLASH -> {
                                    tokenOps[tokenOps.lastIndex] = OP_DOUBLE_STAR
                                    tokenChars[tokenChars.lastIndex] = '\u0000'
                                }
                                else -> {
                                    tokenOps.add(OP_DOUBLE_STAR)
                                    tokenChars.add('\u0000')
                                }
                            }
                            i++
                        }
                    } else {
                        val prev = tokenOps.lastOrNull()
                        if (prev != OP_SINGLE_STAR && prev != OP_DOUBLE_STAR) {
                            tokenOps.add(OP_SINGLE_STAR)
                            tokenChars.add('\u0000')
                        }
                    }
                }
                '?' -> {
                    tokenOps.add(OP_QUESTION)
                    tokenChars.add('\u0000')
                }
                else -> {
                    tokenOps.add(OP_LITERAL)
                    tokenChars.add(c)
                }
            }
            i++
        }

        var wildcardCount = 0
        var stateCount = 0
        for (op in tokenOps) {
            when (op) {
                TOKEN_DOUBLE_STAR_SLASH -> {
                    wildcardCount++
                    stateCount += 2
                }
                OP_SINGLE_STAR, OP_DOUBLE_STAR, OP_QUESTION -> {
                    wildcardCount++
                    stateCount++
                }
                else -> stateCount++
            }
        }
        if (wildcardCount > MAX_WILDCARDS_PER_PATTERN) return null

        val ops = ByteArray(stateCount)
        val chars = CharArray(stateCount)
        var s = 0
        for (idx in tokenOps.indices) {
            val op = tokenOps[idx]
            if (op == TOKEN_DOUBLE_STAR_SLASH) {
                ops[s] = OP_SKIP_OR_ENTER
                chars[s] = '\u0000'
                ops[s + 1] = OP_ANY_UNTIL_SLASH
                chars[s + 1] = '\u0000'
                s += 2
            } else {
                ops[s] = op
                chars[s] = tokenChars[idx]
                s++
            }
        }

        return GlobMatcher(ops, chars, anchored)
    }

    fun evaluatePath(relativePath: String, isDirectory: Boolean, initialIgnored: Boolean = false): Boolean {
        val normalized = relativePath.replace('\\', '/').trimStart('/')
        if (normalized.isEmpty()) return initialIgnored
        if (!isDirectory && MarkdownFormatter.isSensitiveFile(normalized)) {
            return true
        }
        var ignored = initialIgnored
        for (rule in patterns) {
            // 目录规则（如 build/）同样忽略其内部文件（如 build/a.js），但不忽略同名普通文件（如 build）
            if (rule.matcher.matches(normalized, requireTrailingSlash = rule.isDirectoryOnly && !isDirectory)) {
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
        private const val OP_LITERAL: Byte = 0
        private const val OP_QUESTION: Byte = 1
        private const val OP_SINGLE_STAR: Byte = 2
        private const val OP_DOUBLE_STAR: Byte = 3
        private const val OP_SKIP_OR_ENTER: Byte = 4
        private const val OP_ANY_UNTIL_SLASH: Byte = 5
        private const val TOKEN_DOUBLE_STAR_SLASH: Byte = 6

        internal const val MAX_LINE_LENGTH = 4096
        internal const val MAX_PATTERN_LENGTH = 1024
        internal const val MAX_WILDCARDS_PER_PATTERN = 128
        internal const val MAX_RULES_PER_FILE = 2000
        internal const val MAX_LINES_PER_FILE = 10_000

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
