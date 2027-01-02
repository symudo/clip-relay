package com.symudo.blockclip

import com.intellij.openapi.application.ApplicationManager
import com.intellij.openapi.application.ReadAction
import com.intellij.openapi.fileEditor.FileDocumentManager
import com.intellij.openapi.fileTypes.UnknownFileType
import com.intellij.openapi.progress.ProcessCanceledException
import com.intellij.openapi.progress.ProgressIndicator
import com.intellij.openapi.project.Project
import com.intellij.openapi.vfs.VirtualFile
import java.io.File
import java.util.Locale
import kotlin.math.ceil
import kotlin.math.max

object MarkdownFormatter {
    const val DEFAULT_MAX_CONTENT_SIZE_MB = 50
    const val MAX_CONTENT_LENGTH: Long = DEFAULT_MAX_CONTENT_SIZE_MB.toLong() * 1024L * 1024L
    const val BLOCK_SEPARATOR = "\n\n---\n\n"

    /**
     * 将用户配置的 MB 上限换算为最大字符/字节数（使用 Long 避免大数值 Int 溢出）。
     * <= 0 表示无限制（Long.MAX_VALUE）。
     */
    fun resolveMaxContentLength(sizeMB: Int): Long {
        if (sizeMB <= 0) {
            return Long.MAX_VALUE
        }
        return sizeMB.toLong() * 1024L * 1024L
    }

    private val isWindows = System.getProperty("os.name").lowercase(Locale.ROOT).contains("win")

    private val binaryExtensions = setOf(
        "png", "jpg", "jpeg", "gif", "webp", "ico", "bmp", "svg",
        "mp3", "wav", "ogg", "flac",
        "mp4", "webm", "mkv", "avi", "mov",
        "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
        "zip", "rar", "7z", "gz", "tar", "bz2",
        "exe", "dll", "so", "dylib", "app", "dmg",
        "class", "jar", "war", "ear",
        "woff", "woff2", "ttf", "otf", "eot",
        "db", "sqlite", "sqlite3", "bin", "dat", "ldb", "sst", "wal", "shm",
        "idx", "pack", "wasm", "node", "pyc", "pyo", "o", "a", "lib", "pdb",
        "hprof", "parquet", "avro", "pb",
        "lockb", "ds_store"
    )

    private val sensitiveExtensions = setOf("pem", "key", "p12", "pfx", "jks", "keystore")

    private val sensitiveExactNames = setOf(
        "id_rsa", "id_dsa", "id_ecdsa", "id_ed25519",
        ".npmrc", ".pypirc", ".netrc"
    )

    private val safeEnvSuffixes = listOf(".example", ".sample", ".template", ".dist")

    private val fileNameToLanguageMap = mapOf(
        "dockerfile" to "dockerfile",
        "makefile" to "makefile",
        "gnumakefile" to "makefile",
        "cmakelists.txt" to "cmake",
        "gemfile" to "ruby",
        "rakefile" to "ruby",
        "vagrantfile" to "ruby",
        "jenkinsfile" to "groovy",
        "justfile" to "just"
    )

    private val extensionToLanguageMap = mapOf(
        "js" to "javascript",
        "mjs" to "javascript",
        "cjs" to "javascript",
        "ts" to "typescript",
        "mts" to "typescript",
        "cts" to "typescript",
        "jsx" to "javascriptreact",
        "tsx" to "typescriptreact",
        "py" to "python",
        "rs" to "rust",
        "rb" to "ruby",
        "cs" to "csharp",
        "sh" to "bash",
        "bash" to "bash",
        "zsh" to "bash",
        "yml" to "yaml",
        "yaml" to "yaml",
        "json" to "json",
        "jsonc" to "jsonc",
        "html" to "html",
        "htm" to "html",
        "css" to "css",
        "scss" to "scss",
        "sass" to "sass",
        "less" to "less",
        "vue" to "vue",
        "svelte" to "svelte",
        "go" to "go",
        "java" to "java",
        "kt" to "kotlin",
        "kts" to "kotlin",
        "cpp" to "cpp",
        "c" to "c",
        "h" to "c",
        "hpp" to "cpp",
        "sql" to "sql",
        "md" to "markdown",
        "xml" to "xml",
        "toml" to "toml",
        "dockerfile" to "dockerfile"
    )

    fun normalizePathKey(path: String, caseInsensitive: Boolean = isWindows): String {
        val normalized = path.replace('\\', '/')
        return if (caseInsensitive) normalized.lowercase(Locale.ROOT) else normalized
    }

    fun isPathUnderDirectory(filePath: String, dirPath: String, caseInsensitive: Boolean = isWindows): Boolean {
        val dirPrefix = normalizePathKey(dirPath, caseInsensitive).trimEnd('/') + "/"
        return normalizePathKey(filePath, caseInsensitive).startsWith(dirPrefix)
    }

    fun isBinaryFile(file: VirtualFile): Boolean {
        val extension = file.extension?.lowercase(Locale.ROOT)
        if (extension != null && binaryExtensions.contains(extension)) {
            return true
        }
        // 在真实 IDE 环境下于 ReadAction 中借助 IntelliJ 自身文件类型系统判定已知二进制文件；
        // 排除 UnknownFileType（其 isBinary 恒为 true，否则未装语言插件的纯文本源码会被误判为二进制），
        // 未知类型交由后续前 8KB 流式 NUL 探测按内容准确判定。
        if (ApplicationManager.getApplication() != null) {
            try {
                val isBinary = ReadAction.compute<Boolean, Throwable> {
                    if (!file.isValid) return@compute false
                    val fileType = file.fileType
                    fileType !== UnknownFileType.INSTANCE && fileType.isBinary
                }
                if (isBinary) {
                    return true
                }
            } catch (ex: Exception) {
                if (ex is ProcessCanceledException) throw ex
            }
        }
        return false
    }

    /**
     * 与 Git 相同的内容级二进制探测：扫描前 sampleSize（默认 8KB）字节中是否包含 NUL (0x00) 空字节。
     * 彻底识别未知扩展名或无后缀的数据库/缓存/索引二进制文件，杜绝 Windows 剪贴板 NUL 截断。
     */
    fun isBinaryBytes(bytes: ByteArray, sampleSize: Int = 8192): Boolean {
        val limit = minOf(bytes.size, sampleSize)
        for (i in 0 until limit) {
            if (bytes[i] == 0.toByte()) {
                return true
            }
        }
        return false
    }

    /**
     * 写入系统剪贴板前的兜底清洗：移除任何 NUL (\0) 字符，防止 Windows CF_UNICODETEXT 截断后续代码。
     */
    fun sanitizeForClipboard(text: String): String {
        return if (text.indexOf('\u0000') >= 0) text.replace("\u0000", "") else text
    }

    /**
     * 判断是否为常见敏感文件（如 .env、密钥证书等）。
     * 保留 .env.example / .env.sample / .env.template / .env.dist 模板文件。
     */
    fun isSensitiveFile(fileName: String): Boolean {
        val lower = File(fileName).name.lowercase(Locale.ROOT)
        if (sensitiveExactNames.contains(lower)) {
            return true
        }
        if (lower == ".env" || lower.startsWith(".env.")) {
            return safeEnvSuffixes.none { lower.endsWith(it) }
        }
        val ext = lower.substringAfterLast('.', "")
        return sensitiveExtensions.contains(ext)
    }

    fun getLanguageByName(fileName: String): String {
        val lower = File(fileName).name.lowercase(Locale.ROOT)
        fileNameToLanguageMap[lower]?.let { return it }
        if (lower.startsWith("dockerfile.")) {
            return "dockerfile"
        }
        val dotIndex = lower.lastIndexOf('.')
        if (dotIndex > 0 && dotIndex < lower.length - 1) {
            val ext = lower.substring(dotIndex + 1)
            return extensionToLanguageMap[ext] ?: ext
        }
        return "plaintext"
    }

    fun getLanguage(file: VirtualFile): String {
        return getLanguageByName(file.name)
    }

    fun getCodeFence(content: String): String {
        val regex = Regex("`{3,}")
        val matches = regex.findAll(content)
        var maxBackticks = 3
        for (match in matches) {
            if (match.value.length >= maxBackticks) {
                maxBackticks = match.value.length + 1
            }
        }
        return "`".repeat(maxBackticks)
    }

    /**
     * 计算人类可读的行号范围（1-based），自动修正跨行选区停在下一行第 0 列导致的 Off-by-one 问题。
     */
    fun formatLineRange(startLineZeroBased: Int, endLineZeroBased: Int, endColumn: Int): String {
        val startLine = startLineZeroBased + 1
        var endLine = endLineZeroBased + 1
        if (endLineZeroBased > startLineZeroBased && endColumn == 0) {
            endLine -= 1
        }
        if (endLine < startLine) {
            endLine = startLine
        }
        return if (startLine == endLine) "line $startLine" else "lines $startLine-$endLine"
    }

    /**
     * 解析 lineRange 字符串中的起始 0-based 行号（用于编辑器跳转定位）。
     */
    fun parseStartLineZeroBased(lineRange: String?): Int {
        if (lineRange.isNullOrBlank()) return 0
        val match = Regex("\\d+").find(lineRange) ?: return 0
        val oneBased = match.value.toIntOrNull() ?: return 0
        return max(0, oneBased - 1)
    }

    /**
     * 轻量级 Token 粗略估算（零外部依赖）：
     * ASCII 约 4 字符 ≈ 1 token，非 ASCII（如中文）约 1.5 字符 ≈ 1 token。
     */
    fun estimateTokens(text: String): Int {
        if (text.isEmpty()) return 0
        var asciiCount = 0
        var nonAsciiCount = 0
        for (ch in text) {
            if (ch.code <= 0x7F) {
                asciiCount++
            } else {
                nonAsciiCount++
            }
        }
        return max(1, ceil(asciiCount / 4.0 + nonAsciiCount / 1.5).toInt())
    }

    fun formatBytes(bytes: Long): String {
        return when {
            bytes < 1024L -> "$bytes B"
            bytes < 1024L * 1024L -> String.format(Locale.US, "%.1f KB", bytes / 1024.0)
            else -> String.format(Locale.US, "%.2f MB", bytes / (1024.0 * 1024.0))
        }
    }

    fun formatTokenCount(tokens: Int): String {
        return if (tokens >= 1000) {
            String.format(Locale.US, "~%.1fk tokens", tokens / 1000.0)
        } else {
            "~$tokens tokens"
        }
    }

    /**
     * 零分配计算字符串的 UTF-8 字节长度（与 String.toByteArray(Charsets.UTF_8).size 字节级等价），
     * 避免大文本统计时额外分配整份临时 ByteArray。
     */
    fun utf8ByteLength(text: String): Long {
        var bytes = 0L
        var i = 0
        val len = text.length
        while (i < len) {
            val ch = text[i]
            val code = ch.code
            when {
                code <= 0x7F -> bytes += 1L
                code <= 0x7FF -> bytes += 2L
                Character.isHighSurrogate(ch) && i + 1 < len && Character.isLowSurrogate(text[i + 1]) -> {
                    bytes += 4L
                    i++
                }
                Character.isSurrogate(ch) -> bytes += 1L
                else -> bytes += 3L
            }
            i++
        }
        return bytes
    }

    fun formatStats(text: String): String {
        val byteSize = utf8ByteLength(text)
        val tokens = estimateTokens(text)
        return "${formatBytes(byteSize)}, ${formatTokenCount(tokens)}"
    }

    fun getRelativePath(file: VirtualFile, project: Project?): String {
        val basePath = project?.basePath
        if (basePath != null) {
            val rawBase = basePath.replace('\\', '/').trimEnd('/')
            val rawFile = file.path.replace('\\', '/')
            val baseNorm = normalizePathKey(rawBase)
            val fileNorm = normalizePathKey(rawFile)
            if (fileNorm.startsWith("$baseNorm/") && rawFile.length > rawBase.length) {
                return rawFile.substring(rawBase.length + 1)
            }
        }
        return file.name
    }

    sealed class FileReadResult {
        data class Ok(val content: String) : FileReadResult()
        object Binary : FileReadResult()
        object Missing : FileReadResult()
        object TooLarge : FileReadResult()
    }

    private fun readFileContentSafely(file: VirtualFile, remainingBudget: Long): FileReadResult {
        if (!file.isValid) {
            return FileReadResult.Missing
        }

        // 优先在 ReadAction 中仅读取已缓存/已打开的 Document（绝不用 getDocument 强行加载未打开文件，
        // 避免绕过前 8KB 二进制探测与物理大小预检，同时排除超大文件的截断预览文档）
        val app = ApplicationManager.getApplication()
        if (app != null) {
            val docText = ReadAction.compute<String?, Throwable> {
                if (!file.isValid) return@compute null
                val fdm = FileDocumentManager.getInstance()
                val doc = fdm.getCachedDocument(file) ?: return@compute null
                if (fdm.isPartialPreviewOfALargeFile(doc)) null else doc.text
            }
            if (docText != null) {
                return if (docText.length.toLong() > remainingBudget) {
                    FileReadResult.TooLarge
                } else {
                    FileReadResult.Ok(docText)
                }
            }
        }

        // 超出剩余预算时先流式读取前 8KB 探测二进制，避免未知二进制文件误报 TooLarge 中断后续复制；
        // 对大于 1MB 的未超限大文件也先做前 8KB 头探测，防止无限制模式下将超大未知二进制整份读入内存
        if (file.length > remainingBudget) {
            return if (isFileHeaderBinary(file)) FileReadResult.Binary else FileReadResult.TooLarge
        }
        if (file.length > 1024L * 1024L && isFileHeaderBinary(file)) {
            return FileReadResult.Binary
        }

        return try {
            val bytes = file.contentsToByteArray()
            if (isBinaryBytes(bytes)) {
                return FileReadResult.Binary
            }
            val text = String(bytes, Charsets.UTF_8)
            if (text.length.toLong() > remainingBudget) {
                FileReadResult.TooLarge
            } else {
                FileReadResult.Ok(text)
            }
        } catch (ex: Exception) {
            if (ex is ProcessCanceledException) throw ex
            FileReadResult.Missing
        }
    }

    private fun isFileHeaderBinary(file: VirtualFile, sampleSize: Int = 8192): Boolean {
        return try {
            file.inputStream.use { stream ->
                val buffer = ByteArray(sampleSize)
                var totalRead = 0
                while (totalRead < sampleSize) {
                    val read = stream.read(buffer, totalRead, sampleSize - totalRead)
                    if (read <= 0) break
                    totalRead += read
                }
                for (i in 0 until totalRead) {
                    if (buffer[i] == 0.toByte()) {
                        return true
                    }
                }
                false
            }
        } catch (ex: Exception) {
            if (ex is ProcessCanceledException) throw ex
            false
        }
    }

    private val xmlIllegalControlRegex = Regex("[\\u0000-\\u0008\\u000B\\u000C\\u000E-\\u001F\\u007F]")
    private val templatePlaceholderRegex = Regex("\\{\\{\\s*(instructions|directory_tree|files|file_count)\\s*\\}\\}")
    private val filesPlaceholderRegex = Regex("\\{\\{\\s*files\\s*\\}\\}")

    private val builtinPromptInstructions: Map<String, String> = mapOf(
        "code_review" to "Review the provided code for bugs, security vulnerabilities, edge cases, performance issues, and maintainability improvements. Prioritize concrete findings with file paths and actionable fixes.",
        "bug_fix" to "Analyze the provided code to identify the root cause of the issue, explain why it occurs, and propose a minimal, safe fix with regression test coverage.",
        "refactor" to "Refactor the provided code to improve clarity, modularity, and maintainability while strictly preserving existing external behavior and public contracts.",
        "explain" to "Explain the architecture, key data flows, and important design decisions in the provided code clearly and concisely."
    )

    fun stripIllegalXmlChars(value: String): String {
        if (value.isEmpty()) return ""
        return xmlIllegalControlRegex.replace(value, "")
    }

    fun escapeXmlAttr(value: String): String {
        return stripIllegalXmlChars(value)
            .replace("&", "&amp;")
            .replace("<", "&lt;")
            .replace(">", "&gt;")
            .replace("\"", "&quot;")
            .replace("'", "&apos;")
    }

    fun escapeXmlText(value: String): String {
        return stripIllegalXmlChars(value)
            .replace("&", "&amp;")
            .replace("<", "&lt;")
            .replace(">", "&gt;")
    }

    fun wrapXmlCdata(value: String): String {
        val clean = stripIllegalXmlChars(value).replace("\r\n", "\n").replace("\r", "\n")
        val safe = clean.replace("]]>", "]]]]><![CDATA[>")
        return "<![CDATA[\n$safe\n]]>"
    }

    fun renderPromptTemplate(
        template: String,
        instructions: String = "",
        directoryTree: String = "",
        files: String = "",
        fileCount: Int = 0
    ): String {
        if (template.isEmpty()) return ""
        return templatePlaceholderRegex.replace(template) { match ->
            when (match.groupValues[1]) {
                "instructions" -> instructions
                "directory_tree" -> directoryTree
                "files" -> files
                "file_count" -> fileCount.toString()
                else -> ""
            }
        }
    }

    fun buildDirectoryTreeText(paths: List<String>): String {
        val cleanPaths = paths.map { it.replace('\\', '/').trim('/') }.filter { it.isNotEmpty() }.distinct().sorted()
        if (cleanPaths.isEmpty()) return "."
        val sb = StringBuilder(".\n")
        cleanPaths.forEachIndexed { idx, p ->
            val connector = if (idx == cleanPaths.lastIndex) "└── " else "├── "
            sb.append(connector).append(p)
            if (idx < cleanPaths.lastIndex) sb.append('\n')
        }
        return sb.toString()
    }

    fun formatXmlFileBlock(
        relativePath: String,
        content: String,
        lineRange: String? = null,
        isBinary: Boolean = false
    ): String {
        val attrs = mutableListOf("path=\"${escapeXmlAttr(relativePath)}\"")
        if (!lineRange.isNullOrBlank()) {
            attrs.add("lines=\"${escapeXmlAttr(lineRange.trim())}\"")
        }
        if (isBinary) {
            attrs.add("binary=\"true\"")
            return "<file ${attrs.joinToString(" ")}>Binary file placeholder: ${escapeXmlText(relativePath)}</file>"
        }
        return "<file ${attrs.joinToString(" ")}>\n${wrapXmlCdata(content)}\n</file>"
    }

    fun formatBinaryFileBlock(
        relativePath: String,
        outputFormat: String = BlockClipSettings.getCurrentOutputFormat()
    ): String {
        return if (BlockClipSettings.normalizeOutputFormat(outputFormat) == BlockClipSettings.OUTPUT_FORMAT_XML) {
            formatXmlFileBlock(relativePath, "", null, isBinary = true)
        } else {
            "File: $relativePath\n"
        }
    }

    fun formatFileBlock(
        relativePath: String,
        language: String,
        content: String,
        lineRange: String? = null,
        outputFormat: String = BlockClipSettings.getCurrentOutputFormat()
    ): String {
        val cleanText = sanitizeForClipboard(content)
        if (BlockClipSettings.normalizeOutputFormat(outputFormat) == BlockClipSettings.OUTPUT_FORMAT_XML) {
            return formatXmlFileBlock(relativePath, cleanText, lineRange, isBinary = false)
        }
        val fence = getCodeFence(cleanText)
        val header = if (!lineRange.isNullOrBlank()) {
            "File: $relativePath ($lineRange)"
        } else {
            "File: $relativePath"
        }
        return "$header\n\n$fence$language\n$cleanText\n$fence\n"
    }

    fun wrapFormattedOutput(
        blocks: List<String>,
        paths: List<String>,
        outputFormat: String = BlockClipSettings.getCurrentOutputFormat(),
        promptTemplate: String = BlockClipSettings.getCurrentPromptTemplate()
    ): String {
        if (blocks.isEmpty()) return ""
        val format = BlockClipSettings.normalizeOutputFormat(outputFormat)
        val trimmedTemplate = promptTemplate.trim()

        if (format == BlockClipSettings.OUTPUT_FORMAT_XML) {
            val filesBody = "<files>\n${blocks.joinToString("\n")}\n</files>"
            if (trimmedTemplate.isEmpty() || trimmedTemplate == "none") {
                return "$filesBody\n"
            }
            val builtinInstruction = builtinPromptInstructions[trimmedTemplate]
            if (builtinInstruction != null) {
                return "<instruction>\n${escapeXmlText(builtinInstruction)}\n</instruction>\n$filesBody\n"
            }
            val tree = buildDirectoryTreeText(paths)
            if (filesPlaceholderRegex.containsMatchIn(trimmedTemplate)) {
                val rendered = renderPromptTemplate(
                    trimmedTemplate,
                    instructions = "",
                    directoryTree = tree,
                    files = filesBody,
                    fileCount = paths.size
                ).trim()
                return "$rendered\n"
            }
            val instructionText = renderPromptTemplate(
                trimmedTemplate,
                instructions = "",
                directoryTree = tree,
                files = "",
                fileCount = paths.size
            ).trim()
            if (instructionText.isEmpty()) {
                return "$filesBody\n"
            }
            return "<instruction>\n${escapeXmlText(instructionText)}\n</instruction>\n$filesBody\n"
        }

        val joined = blocks.joinToString(BLOCK_SEPARATOR)
        if (trimmedTemplate.isEmpty() || trimmedTemplate == "none") {
            return joined
        }
        val builtinInstruction = builtinPromptInstructions[trimmedTemplate]
        if (builtinInstruction != null) {
            return "$builtinInstruction\n\n$joined"
        }
        val tree = buildDirectoryTreeText(paths)
        if (filesPlaceholderRegex.containsMatchIn(trimmedTemplate)) {
            return renderPromptTemplate(
                trimmedTemplate,
                instructions = "",
                directoryTree = tree,
                files = joined,
                fileCount = paths.size
            ).trim()
        }
        val header = renderPromptTemplate(
            trimmedTemplate,
            instructions = "",
            directoryTree = tree,
            files = "",
            fileCount = paths.size
        ).trim()
        return if (header.isNotEmpty()) "$header\n\n$joined" else joined
    }

    fun formatSelection(
        file: VirtualFile,
        project: Project?,
        selectedText: String,
        lineRange: String,
        outputFormat: String = BlockClipSettings.getCurrentOutputFormat(),
        promptTemplate: String = BlockClipSettings.getCurrentPromptTemplate()
    ): String {
        val relativePath = getRelativePath(file, project)
        val language = getLanguage(file)
        val block = formatFileBlock(relativePath, language, selectedText, lineRange, outputFormat)
        return sanitizeForClipboard(wrapFormattedOutput(listOf(block), listOf(relativePath), outputFormat, promptTemplate))
    }

    data class ProcessResult(
        val content: String,
        val processedCount: Int,
        val stoppedEarly: Boolean,
        val skippedMissingCount: Int = 0,
        val firstProcessedFileName: String? = null
    )

    fun processFiles(
        files: List<VirtualFile>,
        project: Project?,
        maxLength: Long = BlockClipSettings.getCurrentMaxLength(),
        indicator: ProgressIndicator? = null,
        outputFormat: String = BlockClipSettings.getCurrentOutputFormat(),
        promptTemplate: String = BlockClipSettings.getCurrentPromptTemplate()
    ): ProcessResult {
        val normalizedFormat = BlockClipSettings.normalizeOutputFormat(outputFormat)
        val separator = if (normalizedFormat == BlockClipSettings.OUTPUT_FORMAT_XML) "\n" else BLOCK_SEPARATOR
        val formattedContents = mutableListOf<String>()
        val processedPaths = mutableListOf<String>()
        var currentLength = 0L
        var stoppedEarly = false
        var skippedMissing = 0
        var firstProcessedFileName: String? = null
        val total = files.size

        if (indicator != null && total > 0) {
            indicator.isIndeterminate = false
        }

        for ((index, file) in files.withIndex()) {
            indicator?.checkCanceled()
            if (indicator != null && total > 0) {
                indicator.fraction = (index + 1).toDouble() / total.toDouble()
                indicator.text2 = "(${index + 1}/$total) ${file.name}"
            }

            val separatorLen = if (formattedContents.isEmpty()) 0L else separator.length.toLong()
            val remaining = if (maxLength == Long.MAX_VALUE) Long.MAX_VALUE else maxLength - currentLength - separatorLen
            if (remaining <= 0L) {
                stoppedEarly = true
                break
            }
            val relativePath = getRelativePath(file, project)
            val block = if (isBinaryFile(file)) {
                formatBinaryFileBlock(relativePath, normalizedFormat)
            } else {
                when (val read = readFileContentSafely(file, remaining)) {
                    is FileReadResult.Missing -> {
                        skippedMissing++
                        continue
                    }
                    is FileReadResult.TooLarge -> {
                        stoppedEarly = true
                        break
                    }
                    is FileReadResult.Binary -> {
                        formatBinaryFileBlock(relativePath, normalizedFormat)
                    }
                    is FileReadResult.Ok -> {
                        val language = getLanguage(file)
                        formatFileBlock(relativePath, language, read.content, null, normalizedFormat)
                    }
                }
            }

            if (block.length.toLong() > remaining) {
                stoppedEarly = true
                break
            }
            if (firstProcessedFileName == null) {
                firstProcessedFileName = file.name
            }
            formattedContents.add(block)
            processedPaths.add(relativePath)
            currentLength += separatorLen + block.length.toLong()
        }

        val finalContent = sanitizeForClipboard(
            wrapFormattedOutput(formattedContents, processedPaths, normalizedFormat, promptTemplate)
        )
        return ProcessResult(finalContent, formattedContents.size, stoppedEarly, skippedMissing, firstProcessedFileName)
    }

    fun formatClipItem(
        item: ClipItem,
        project: Project?,
        outputFormat: String = BlockClipSettings.getCurrentOutputFormat()
    ): String {
        val normalizedFormat = BlockClipSettings.normalizeOutputFormat(outputFormat)
        val relativePath = item.relativePath.ifEmpty { getRelativePath(item.file, project) }
        if (!item.isSnippet && isBinaryFile(item.file)) {
            return formatBinaryFileBlock(relativePath, normalizedFormat)
        }

        val fileContent = if (item.isSnippet) {
            item.snippetContent ?: ""
        } else {
            when (val read = readFileContentSafely(item.file, BlockClipSettings.getCurrentMaxLength())) {
                is FileReadResult.Binary -> return formatBinaryFileBlock(relativePath, normalizedFormat)
                is FileReadResult.Ok -> read.content
                else -> ""
            }
        }

        return formatFileBlock(relativePath, item.language, fileContent, item.lineRange, normalizedFormat)
    }

    fun processClipItems(
        items: List<ClipItem>,
        project: Project?,
        maxLength: Long = BlockClipSettings.getCurrentMaxLength(),
        indicator: ProgressIndicator? = null,
        outputFormat: String = BlockClipSettings.getCurrentOutputFormat(),
        promptTemplate: String = BlockClipSettings.getCurrentPromptTemplate()
    ): ProcessResult {
        val normalizedFormat = BlockClipSettings.normalizeOutputFormat(outputFormat)
        val separator = if (normalizedFormat == BlockClipSettings.OUTPUT_FORMAT_XML) "\n" else BLOCK_SEPARATOR
        val formattedContents = mutableListOf<String>()
        val processedPaths = mutableListOf<String>()
        var currentLength = 0L
        var stoppedEarly = false
        var skippedMissing = 0
        var firstProcessedFileName: String? = null
        val total = items.size

        if (indicator != null && total > 0) {
            indicator.isIndeterminate = false
        }

        for ((index, item) in items.withIndex()) {
            indicator?.checkCanceled()
            if (indicator != null && total > 0) {
                indicator.fraction = (index + 1).toDouble() / total.toDouble()
                indicator.text2 = "(${index + 1}/$total) ${item.file.name}"
            }

            val separatorLen = if (formattedContents.isEmpty()) 0L else separator.length.toLong()
            val remaining = if (maxLength == Long.MAX_VALUE) Long.MAX_VALUE else maxLength - currentLength - separatorLen
            if (remaining <= 0L) {
                stoppedEarly = true
                break
            }
            val relativePath = item.relativePath.ifEmpty { getRelativePath(item.file, project) }
            val block = if (!item.isSnippet && isBinaryFile(item.file)) {
                formatBinaryFileBlock(relativePath, normalizedFormat)
            } else if (item.isSnippet) {
                val content = item.snippetContent ?: ""
                formatFileBlock(relativePath, item.language, content, item.lineRange, normalizedFormat)
            } else {
                when (val read = readFileContentSafely(item.file, remaining)) {
                    is FileReadResult.Missing -> {
                        skippedMissing++
                        continue
                    }
                    is FileReadResult.TooLarge -> {
                        stoppedEarly = true
                        break
                    }
                    is FileReadResult.Binary -> {
                        formatBinaryFileBlock(relativePath, normalizedFormat)
                    }
                    is FileReadResult.Ok -> {
                        formatFileBlock(relativePath, item.language, read.content, null, normalizedFormat)
                    }
                }
            }

            if (block.length.toLong() > remaining) {
                stoppedEarly = true
                break
            }
            if (firstProcessedFileName == null) {
                firstProcessedFileName = item.file.name
            }
            formattedContents.add(block)
            processedPaths.add(relativePath)
            currentLength += separatorLen + block.length.toLong()
        }

        val finalContent = sanitizeForClipboard(
            wrapFormattedOutput(formattedContents, processedPaths, normalizedFormat, promptTemplate)
        )
        return ProcessResult(finalContent, formattedContents.size, stoppedEarly, skippedMissing, firstProcessedFileName)
    }
}
