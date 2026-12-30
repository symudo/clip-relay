package com.symudo.blockclip

import com.intellij.openapi.progress.ProcessCanceledException
import com.intellij.openapi.progress.ProgressIndicator
import com.intellij.openapi.vfs.VFileProperty
import com.intellij.openapi.vfs.VirtualFile
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.io.TempDir
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.lang.reflect.Proxy
import java.nio.file.Files
import java.text.MessageFormat
import java.util.Properties

class GitIgnoreFilterTest {

    private class FsVirtualFile(private val file: File) : VirtualFile() {
        override fun getName(): String = file.name
        override fun getFileSystem() = throw UnsupportedOperationException()
        override fun getPath(): String = file.absolutePath.replace('\\', '/')
        override fun isWritable(): Boolean = false
        override fun isDirectory(): Boolean = file.isDirectory
        override fun isValid(): Boolean = file.exists()
        override fun getParent(): VirtualFile? = file.parentFile?.let { FsVirtualFile(it) }
        override fun getChildren(): Array<VirtualFile> =
            file.listFiles()?.map { FsVirtualFile(it) }?.toTypedArray() ?: emptyArray()
        override fun getOutputStream(requestor: Any?, newModificationStamp: Long, newTimeStamp: Long): OutputStream =
            throw UnsupportedOperationException()
        override fun contentsToByteArray(): ByteArray = file.readBytes()
        override fun getTimeStamp(): Long = file.lastModified()
        override fun getLength(): Long = file.length()
        override fun refresh(asynchronous: Boolean, recursive: Boolean, postRunnable: Runnable?) {}
        override fun getInputStream(): InputStream = file.inputStream()
    }

    @Test
    fun testDefaultIgnoredAndSensitiveRules(@TempDir tempDir: File) {
        val filter = GitIgnoreFilter(tempDir)

        assertTrue(filter.isIgnoredPath(".git", true))
        assertTrue(filter.isIgnoredPath("node_modules", true))
        assertTrue(filter.isIgnoredPath("packages/web/dist", true))
        assertTrue(filter.isIgnoredPath(".idea", true))
        assertTrue(filter.isIgnoredPath("pnpm-lock.yaml", false))

        assertTrue(filter.isIgnoredPath(".env", false))
        assertTrue(filter.isIgnoredPath(".env.production", false))
        assertTrue(filter.isIgnoredPath("certs/private.key", false))
        assertFalse(filter.isIgnoredPath(".env.example", false))
        assertFalse(filter.isIgnoredPath("src/main.ts", false))
    }

    @Test
    fun testCustomGitIgnoreRulesWithBracketsAndPathAnchoring(@TempDir tempDir: File) {
        val gitignoreFile = File(tempDir, ".gitignore")
        gitignoreFile.writeText(
            """
            # Comments
            *.log
            temp/
            !important.log
            src/generated/
            cache[1].dat
            **/snapshots/
            """.trimIndent()
        )

        val filter = GitIgnoreFilter(tempDir)
        filter.loadGitIgnore(gitignoreFile)

        assertTrue(filter.isIgnoredPath("debug.log", false))
        assertTrue(filter.isIgnoredPath("logs/error.log", false))
        assertFalse(filter.isIgnoredPath("important.log", false))

        // 目录规则 temp/ 忽略目录本身及其内部文件，不误伤同名普通文件
        assertTrue(filter.isIgnoredPath("temp", true))
        assertTrue(filter.isIgnoredPath("temp/a.txt", false))
        assertFalse(filter.isIgnoredPath("temp", false))

        // 含斜杠规则锚定在根目录
        assertTrue(filter.isIgnoredPath("src/generated", true))
        assertTrue(filter.isIgnoredPath("src/generated/api.ts", false))
        assertFalse(filter.isIgnoredPath("other/src/generated", true))

        // 含方括号文件名正确转义匹配
        assertTrue(filter.isIgnoredPath("cache[1].dat", false))
        assertFalse(filter.isIgnoredPath("cache1.dat", false))

        // **/ 规则同时命中根目录与任意深层目录
        assertTrue(filter.isIgnoredPath("snapshots", true))
        assertTrue(filter.isIgnoredPath("snapshots/a.snap", false))
        assertTrue(filter.isIgnoredPath("packages/ui/snapshots", true))
        assertTrue(filter.isIgnoredPath("packages/ui/snapshots/btn.snap", false))
    }

    @Test
    fun testNestedGitIgnoreNegationOverridesParentButNotSensitiveFiles(@TempDir tempDir: File) {
        // 根目录忽略所有 *.log
        File(tempDir, ".gitignore").writeText("\uFEFF*.log\n")
        val subDir = File(tempDir, "sub").apply { mkdirs() }
        // 子目录反选 important.log，并尝试反选敏感文件 .env（敏感文件必须依然被拦截）
        File(subDir, ".gitignore").writeText("!important.log\n!.env\n")

        File(subDir, "important.log").writeText("keep me")
        File(subDir, "debug.log").writeText("ignore me")
        File(subDir, ".env").writeText("SECRET=123")
        File(subDir, "App.kt").writeText("fun main() {}")

        val collected = GitIgnoreFilter.collectAllFiles(FsVirtualFile(tempDir), tempDir)
        val names = collected.map { it.name }.toSet()

        assertTrue(names.contains("important.log"), "Subdirectory negation rule should override parent *.log")
        assertTrue(names.contains("App.kt"))
        assertFalse(names.contains("debug.log"), "Non-negated log should stay ignored")
        assertFalse(names.contains(".env"), "Sensitive file must never be re-included by negation")
    }

    @Test
    fun testExternalFolderOutsideProjectBaseStillAppliesDefaultsAndLocalExclude(@TempDir tempDir: File) {
        val projectBase = File(tempDir, "projectA").apply { mkdirs() }
        val externalLib = File(tempDir, "shared-lib").apply { mkdirs() }

        File(externalLib, "node_modules/pkg").mkdirs()
        File(externalLib, "node_modules/pkg/index.js").writeText("module.exports = {}")
        File(externalLib, ".git/info").mkdirs()
        File(externalLib, ".git/info/exclude").writeText("*.local\n")
        File(externalLib, "secret.local").writeText("local only")
        File(externalLib, "util.ts").writeText("export const ok = true")

        val collected = GitIgnoreFilter.collectAllFiles(FsVirtualFile(externalLib), projectBase)
        val names = collected.map { it.name }.toSet()

        assertEquals(setOf("util.ts"), names)
    }

    @Test
    fun testExplicitlyCopyingIgnoredFolderAndGitExcludePrecedence(@TempDir tempDir: File) {
        // 验证 .git/info/exclude 优先级高于根 .gitignore
        File(tempDir, ".gitignore").writeText("*.log\n")
        File(tempDir, ".git/info").mkdirs()
        File(tempDir, ".git/info/exclude").writeText("!override.log\n")
        File(tempDir, "override.log").writeText("keep")
        File(tempDir, "other.log").writeText("skip")

        val rootCollected = GitIgnoreFilter.collectAllFiles(FsVirtualFile(tempDir), tempDir).map { it.name }.toSet()
        assertTrue(rootCollected.contains("override.log"), ".git/info/exclude should override root .gitignore")
        assertFalse(rootCollected.contains("other.log"))

        // 验证主动复制自身被默认规则忽略的目录（如 dist）时，其内部有效代码不会被全部过滤为空
        val distDir = File(tempDir, "dist").apply { mkdirs() }
        File(distDir, "bundle.js").writeText("console.log(1)")
        File(distDir, "node_modules/a").mkdirs()
        File(distDir, "node_modules/a/b.js").writeText("ignored")

        val distCollected = GitIgnoreFilter.collectAllFiles(FsVirtualFile(distDir), tempDir).map { it.name }.toSet()
        assertEquals(setOf("bundle.js"), distCollected)
    }

    private class PathVirtualFile(
        private val rawPath: String,
        private val dir: Boolean = false,
        private val valid: Boolean = true
    ) : VirtualFile() {
        override fun getName(): String = rawPath.replace('\\', '/').substringAfterLast('/')
        override fun getFileSystem() = throw UnsupportedOperationException()
        override fun getPath(): String = rawPath
        override fun isWritable(): Boolean = false
        override fun isDirectory(): Boolean = dir
        override fun isValid(): Boolean = valid
        override fun getParent(): VirtualFile? = null
        override fun getChildren(): Array<VirtualFile> = emptyArray()
        override fun getOutputStream(requestor: Any?, newModificationStamp: Long, newTimeStamp: Long): OutputStream =
            throw UnsupportedOperationException()
        override fun contentsToByteArray(): ByteArray = ByteArray(0)
        override fun getTimeStamp(): Long = 0
        override fun getLength(): Long = 0
        override fun refresh(asynchronous: Boolean, recursive: Boolean, postRunnable: Runnable?) {}
        override fun getInputStream(): InputStream = throw UnsupportedOperationException()
    }

    @Test
    fun testDeduplicateFilesPreservesOrderAndRespectsCaseSensitivity() {
        val winUpper = PathVirtualFile("D:\\Proj\\Src\\App.kt")
        val winLower = PathVirtualFile("d:/proj/src/app.kt")
        val other = PathVirtualFile("D:\\Proj\\Src\\Util.kt")

        val caseInsensitiveResult = GitIgnoreFilter.deduplicateFiles(
            listOf(winUpper, other, winLower),
            caseInsensitive = true
        )
        assertEquals(listOf(winUpper, other), caseInsensitiveResult)

        val unixUpper = PathVirtualFile("/proj/src/App.kt")
        val unixLower = PathVirtualFile("/proj/src/app.kt")
        val unixDup = PathVirtualFile("/proj/src/App.kt")

        val caseSensitiveResult = GitIgnoreFilter.deduplicateFiles(
            listOf(unixUpper, unixLower, unixDup),
            caseInsensitive = false
        )
        assertEquals(listOf(unixUpper, unixLower), caseSensitiveResult)
        assertEquals(emptyList<VirtualFile>(), GitIgnoreFilter.deduplicateFiles(emptyList()))
    }

    @Test
    fun testCollectFilesFromTargetsMultiFolderMixedAndOverlapDeduplication(@TempDir tempDir: File) {
        File(tempDir, ".gitignore").writeText("*.log\n")

        val srcDir = File(tempDir, "src").apply { mkdirs() }
        val subDir = File(srcDir, "sub").apply { mkdirs() }
        val docsDir = File(tempDir, "docs").apply { mkdirs() }
        val ignoredDir = File(srcDir, "node_modules/pkg").apply { mkdirs() }
        val distDir = File(tempDir, "dist").apply { mkdirs() }

        val mainKt = File(srcDir, "Main.kt").apply { writeText("fun main() {}") }
        val helperKt = File(subDir, "Helper.kt").apply { writeText("fun help() {}") }
        File(srcDir, "trace.log").writeText("ignored inside dir")
        File(srcDir, ".env").writeText("SECRET=1")
        File(ignoredDir, "dep.js").writeText("ignored dep")
        val guideMd = File(docsDir, "guide.md").apply { writeText("# Guide") }
        val explicitLog = File(tempDir, "explicit.log").apply { writeText("explicitly selected") }
        val explicitEnv = File(tempDir, ".env").apply { writeText("EXPLICIT_ENV=1") }
        val distBundle = File(distDir, "bundle.js").apply { writeText("console.log(1)") }

        // 1. 混合多选：显式文件 + 父目录 + 重叠子文件 + 重叠子目录 + 另一个目录 + 显式选中忽略目录 + 无效条目
        val invalidEntry = PathVirtualFile("${tempDir.absolutePath}/deleted.kt", valid = false)
        val targets = listOf(
            FsVirtualFile(explicitLog),
            FsVirtualFile(srcDir),
            FsVirtualFile(mainKt),
            FsVirtualFile(subDir),
            FsVirtualFile(docsDir),
            FsVirtualFile(explicitEnv),
            FsVirtualFile(distDir),
            invalidEntry
        )

        val collected = GitIgnoreFilter.collectFilesFromTargets(targets, tempDir)
        val collectedKeys = collected.map { MarkdownFormatter.normalizePathKey(it.path) }

        // 绝无重复路径
        assertEquals(collectedKeys.distinct(), collectedKeys)

        val expectedSet = setOf(
            MarkdownFormatter.normalizePathKey(explicitLog.absolutePath),
            MarkdownFormatter.normalizePathKey(mainKt.absolutePath),
            MarkdownFormatter.normalizePathKey(helperKt.absolutePath),
            MarkdownFormatter.normalizePathKey(guideMd.absolutePath),
            MarkdownFormatter.normalizePathKey(explicitEnv.absolutePath),
            MarkdownFormatter.normalizePathKey(distBundle.absolutePath)
        )
        assertEquals(expectedSet, collectedKeys.toSet())
        // 显式先选中的文件排在首位，保持选择顺序
        assertEquals(MarkdownFormatter.normalizePathKey(explicitLog.absolutePath), collectedKeys.first())

        // 2. 先选文件再选其父目录：保序保留首个且不重复
        val reverseCollected = GitIgnoreFilter.collectFilesFromTargets(
            listOf(FsVirtualFile(mainKt), FsVirtualFile(srcDir)),
            tempDir
        )
        val reverseKeys = reverseCollected.map { MarkdownFormatter.normalizePathKey(it.path) }
        assertEquals(reverseKeys.distinct(), reverseKeys)
        assertEquals(MarkdownFormatter.normalizePathKey(mainKt.absolutePath), reverseKeys.first())
        assertTrue(reverseKeys.contains(MarkdownFormatter.normalizePathKey(helperKt.absolutePath)))
        assertEquals(2, reverseKeys.size)
    }

    @Test
    fun testCollectFilesFromTargetsPropagatesCancellationAndReportsProgress(@TempDir tempDir: File) {
        val dirA = File(tempDir, "dirA").apply { mkdirs() }
        val dirB = File(tempDir, "dirB").apply { mkdirs() }
        for (i in 1..15) {
            File(dirA, "a$i.kt").writeText("val a$i = $i")
            File(dirB, "b$i.kt").writeText("val b$i = $i")
        }

        fun createTestIndicator(
            reportedTexts: MutableList<String> = mutableListOf(),
            cancelAfterChecks: Int? = null
        ): ProgressIndicator {
            var checkCount = 0
            return Proxy.newProxyInstance(
                ProgressIndicator::class.java.classLoader,
                arrayOf(ProgressIndicator::class.java)
            ) { _, method, args ->
                when (method.name) {
                    "checkCanceled" -> {
                        checkCount++
                        if (cancelAfterChecks != null && checkCount > cancelAfterChecks) {
                            throw ProcessCanceledException()
                        }
                        null
                    }
                    "isCanceled" -> cancelAfterChecks != null && checkCount >= cancelAfterChecks
                    "setText2" -> {
                        val text = args?.firstOrNull() as? String
                        if (text != null) reportedTexts.add(text)
                        null
                    }
                    "isIndeterminate", "isRunning", "isModal", "isPopupWasShown", "isShowing" -> false
                    "getFraction" -> 0.0
                    else -> null
                }
            } as ProgressIndicator
        }

        val reportedTexts = mutableListOf<String>()
        val trackingIndicator = createTestIndicator(reportedTexts = reportedTexts)
        val collected = GitIgnoreFilter.collectFilesFromTargets(
            listOf(FsVirtualFile(dirA), FsVirtualFile(dirB)),
            tempDir,
            indicator = trackingIndicator
        )
        assertEquals(30, collected.size)
        // 验证跨目录累计计数：首次在 1，第二次在 21（而非在 dirB 重置回 1）
        assertEquals(listOf("Scanning (1)...", "Scanning (21)..."), reportedTexts)

        // 验证立即取消与扫描中途取消均抛出 ProcessCanceledException，绝不吞掉
        assertThrows(ProcessCanceledException::class.java) {
            GitIgnoreFilter.collectFilesFromTargets(
                listOf(FsVirtualFile(dirA), FsVirtualFile(dirB)),
                tempDir,
                indicator = createTestIndicator(cancelAfterChecks = 0)
            )
        }
        assertThrows(ProcessCanceledException::class.java) {
            GitIgnoreFilter.collectFilesFromTargets(
                listOf(FsVirtualFile(dirA), FsVirtualFile(dirB)),
                tempDir,
                indicator = createTestIndicator(cancelAfterChecks = 5)
            )
        }
    }

    @Test
    fun testSkipsSymbolicLinksDuringRecursiveTraversal(@TempDir tempDir: File) {
        val workspaceDir = File(tempDir, "workspace").apply { mkdirs() }
        val docsDir = File(workspaceDir, "docs").apply { mkdirs() }
        val nestedDir = File(docsDir, "nested").apply { mkdirs() }
        val outsideDir = File(tempDir, "outside").apply { mkdirs() }
        val outsideSubDir = File(outsideDir, "sub").apply { mkdirs() }

        val legitFile = File(docsDir, "legit.txt").apply { writeText("legit_content") }
        val nestedFile = File(nestedDir, "inner.kt").apply { writeText("val inner = 1") }
        val envFile = File(workspaceDir, ".env").apply { writeText("SECRET_KEY=sensitive_env_symlink_bypass") }
        val outsideFile = File(outsideDir, "secret.txt").apply { writeText("outside_file_symlink") }
        File(outsideSubDir, "leak.txt").writeText("outside_dir_symlink")

        val fileSymlink = File(docsDir, "note.txt").toPath()
        val envSymlink = File(docsDir, "config.txt").toPath()
        val dirSymlink = File(docsDir, "ext").toPath()

        Files.createSymbolicLink(fileSymlink, outsideFile.toPath())
        Files.createSymbolicLink(envSymlink, envFile.toPath())
        Files.createSymbolicLink(dirSymlink, outsideSubDir.toPath())

        val collected = GitIgnoreFilter.collectAllFiles(FsVirtualFile(docsDir), workspaceDir)
        val collectedKeys = collected.map { MarkdownFormatter.normalizePathKey(it.path) }.toSet()

        assertEquals(
            setOf(
                MarkdownFormatter.normalizePathKey(legitFile.absolutePath),
                MarkdownFormatter.normalizePathKey(nestedFile.absolutePath)
            ),
            collectedKeys,
            "Only regular files inside docs should be collected; symlinks must be skipped"
        )

        val collectedViaTargets = GitIgnoreFilter.collectFilesFromTargets(listOf(FsVirtualFile(docsDir)), workspaceDir)
        val targetKeys = collectedViaTargets.map { MarkdownFormatter.normalizePathKey(it.path) }.toSet()
        assertEquals(collectedKeys, targetKeys)

        // Starting folder that is itself a symlink pointing outside the workspace root must be skipped
        val directSymlinkFolderCollected = GitIgnoreFilter.collectAllFiles(FsVirtualFile(dirSymlink.toFile()), workspaceDir)
        assertTrue(directSymlinkFolderCollected.isEmpty(), "Symlink starting folder must not be traversed")

        // Also verify VFileProperty.SYMLINK flag is respected even for virtual files
        val vfsSymlinkChild = object : VirtualFile() {
            override fun getName(): String = "virtual-link.txt"
            override fun getFileSystem() = throw UnsupportedOperationException()
            override fun getPath(): String = "${docsDir.absolutePath}/virtual-link.txt"
            override fun isWritable(): Boolean = false
            override fun isDirectory(): Boolean = false
            override fun isValid(): Boolean = true
            override fun `is`(property: VFileProperty): Boolean = property == VFileProperty.SYMLINK
            override fun getParent(): VirtualFile? = null
            override fun getChildren(): Array<VirtualFile> = emptyArray()
            override fun getOutputStream(requestor: Any?, newModificationStamp: Long, newTimeStamp: Long): OutputStream =
                throw UnsupportedOperationException()
            override fun contentsToByteArray(): ByteArray = "virtual_symlink".toByteArray()
            override fun getTimeStamp(): Long = 0
            override fun getLength(): Long = 0
            override fun refresh(asynchronous: Boolean, recursive: Boolean, postRunnable: Runnable?) {}
            override fun getInputStream(): InputStream = throw UnsupportedOperationException()
        }
        val dirWithVfsSymlink = object : VirtualFile() {
            override fun getName(): String = docsDir.name
            override fun getFileSystem() = throw UnsupportedOperationException()
            override fun getPath(): String = docsDir.absolutePath.replace('\\', '/')
            override fun isWritable(): Boolean = false
            override fun isDirectory(): Boolean = true
            override fun isValid(): Boolean = true
            override fun getParent(): VirtualFile? = null
            override fun getChildren(): Array<VirtualFile> = arrayOf(FsVirtualFile(legitFile), vfsSymlinkChild)
            override fun getOutputStream(requestor: Any?, newModificationStamp: Long, newTimeStamp: Long): OutputStream =
                throw UnsupportedOperationException()
            override fun contentsToByteArray(): ByteArray = ByteArray(0)
            override fun getTimeStamp(): Long = 0
            override fun getLength(): Long = 0
            override fun refresh(asynchronous: Boolean, recursive: Boolean, postRunnable: Runnable?) {}
            override fun getInputStream(): InputStream = throw UnsupportedOperationException()
        }
        val vfsCollected = GitIgnoreFilter.collectAllFiles(dirWithVfsSymlink, workspaceDir)
        assertEquals(listOf("legit.txt"), vfsCollected.map { it.name })
    }

    @Test
    fun testResourceBundlesKeysAndMessageFormatIntegrity() {
        val enProps = Properties()
        val zhProps = Properties()
        javaClass.classLoader.getResourceAsStream("messages/BlockClipBundle.properties")!!.reader(Charsets.UTF_8)
            .use { enProps.load(it) }
        javaClass.classLoader.getResourceAsStream("messages/BlockClipBundle_zh_CN.properties")!!.reader(Charsets.UTF_8)
            .use { zhProps.load(it) }

        assertEquals(enProps.stringPropertyNames(), zhProps.stringPropertyNames(), "EN and ZH bundle keys must match")

        // 校验每条含占位符的文案都可被 MessageFormat 正常格式化且不被裸单引号破坏
        val placeholderRegex = Regex("\\{(\\d+)}")
        for (key in enProps.stringPropertyNames()) {
            val enVal = enProps.getProperty(key)
            val zhVal = zhProps.getProperty(key)
            val enPlaceholders = placeholderRegex.findAll(enVal).map { it.groupValues[1] }.toSet()
            val zhPlaceholders = placeholderRegex.findAll(zhVal).map { it.groupValues[1] }.toSet()
            assertEquals(enPlaceholders, zhPlaceholders, "Placeholders mismatch for key: $key")

            if (enPlaceholders.isNotEmpty()) {
                val maxIdx = enPlaceholders.maxOf { it.toInt() }
                val args = Array<Any>(maxIdx + 1) { i -> "ARG_$i" }
                val formattedEn = MessageFormat.format(enVal, *args)
                val formattedZh = MessageFormat.format(zhVal, *args)
                for (i in 0..maxIdx) {
                    assertTrue(formattedEn.contains("ARG_$i"), "EN MessageFormat dropped placeholder {$i} for key: $key -> $formattedEn")
                    assertTrue(formattedZh.contains("ARG_$i"), "ZH MessageFormat dropped placeholder {$i} for key: $key -> $formattedZh")
                }
            }
        }
    }

    @Test
    fun testPathologicalGlobPatternsRunInLinearTime(@TempDir tempDir: File) {
        val gitignoreFile = File(tempDir, ".gitignore")
        val repeatedDoubleStarSlash = "**/".repeat(25) + "nonexistent.txt"
        val repeatedMixedDoubleStar = "**/".repeat(10) + "a/" + "**/".repeat(10) + "b/" + "**/".repeat(10) + "z.log"
        val alternatingSingleStar = "a*".repeat(24) + "b"
        val leadingSingleStarChain = "*a".repeat(24) + "*z"
        val collapsedStars = "*".repeat(40) + "target.tmp"
        val collapsedDoubleStarDir = "**/".repeat(30) + "snapshots/"

        gitignoreFile.writeText(
            listOf(
                repeatedDoubleStarSlash,
                repeatedMixedDoubleStar,
                alternatingSingleStar,
                leadingSingleStarChain,
                collapsedStars,
                collapsedDoubleStarDir
            ).joinToString("\n")
        )

        val filter = GitIgnoreFilter(tempDir, includeDefaults = false)
        assertTrue(filter.loadGitIgnore(gitignoreFile))

        val deepNonMatchingPath = (1..40).joinToString("/") { "dir$it" } + "/file.kt"
        val deepWithABNonMatching = "a/" + (1..25).joinToString("/") { "a" } + "/b/" + (1..25).joinToString("/") { "b" } + "/c.kt"
        val repeatedANonMatching = "a".repeat(80) + "c"
        val nestedRepeatedANonMatching = "pkg/sub/" + "a".repeat(80) + "c"

        val startNanos = System.nanoTime()
        assertFalse(filter.isIgnoredPath(deepNonMatchingPath, false))
        assertFalse(filter.isIgnoredPath(deepWithABNonMatching, false))
        assertFalse(filter.isIgnoredPath(repeatedANonMatching, false))
        assertFalse(filter.isIgnoredPath(nestedRepeatedANonMatching, false))
        val elapsedMs = (System.nanoTime() - startNanos) / 1_000_000L

        assertTrue(elapsedMs < 500L, "Glob evaluation should finish in linear time (<500ms), took ${elapsedMs}ms")

        // Collapsed wildcards still preserve expected matching semantics
        assertTrue(filter.isIgnoredPath("packages/ui/snapshots/btn.snap", false))
        assertTrue(filter.isIgnoredPath("snapshots", true))
        assertFalse(filter.isIgnoredPath("snapshots", false))
        assertTrue(filter.isIgnoredPath("foo/bar/my_target.tmp", false))
    }

    @Test
    fun testGlobMatcherSemanticsEdgeCases(@TempDir tempDir: File) {
        val gitignoreFile = File(tempDir, ".gitignore")
        gitignoreFile.writeText(
            """
            a/**/b
            foo/**
            file?.txt
            /root.log
            a+b(c)$^{1,2}.txt
            onlydir/
            """.trimIndent()
        )

        val filter = GitIgnoreFilter(tempDir, includeDefaults = false)
        assertTrue(filter.loadGitIgnore(gitignoreFile))

        // a/**/b matches 0 or more intermediate directories, anchored to root
        assertTrue(filter.isIgnoredPath("a/b", false))
        assertTrue(filter.isIgnoredPath("a/x/b", false))
        assertTrue(filter.isIgnoredPath("a/x/y/b", false))
        assertFalse(filter.isIgnoredPath("a/xb", false))
        assertFalse(filter.isIgnoredPath("prefix/a/b", false))

        // foo/** matches anything inside foo/, not foo itself
        assertTrue(filter.isIgnoredPath("foo/a.txt", false))
        assertTrue(filter.isIgnoredPath("foo/sub/b.txt", false))
        assertFalse(filter.isIgnoredPath("foo", true))
        assertFalse(filter.isIgnoredPath("bar/foo/a.txt", false))

        // ? matches exactly one non-slash character
        assertTrue(filter.isIgnoredPath("file1.txt", false))
        assertTrue(filter.isIgnoredPath("sub/fileA.txt", false))
        assertFalse(filter.isIgnoredPath("file.txt", false))
        assertFalse(filter.isIgnoredPath("file12.txt", false))
        assertFalse(filter.isIgnoredPath("file/.txt", false))

        // Leading slash anchors to root
        assertTrue(filter.isIgnoredPath("root.log", false))
        assertFalse(filter.isIgnoredPath("sub/root.log", false))

        // Regex metacharacters match literally
        assertTrue(filter.isIgnoredPath("a+b(c)$^{1,2}.txt", false))
        assertFalse(filter.isIgnoredPath("aaab(c).txt", false))

        // Directory-only rule matches directory & descendants, not same-named file
        assertTrue(filter.isIgnoredPath("onlydir", true))
        assertTrue(filter.isIgnoredPath("onlydir/child.txt", false))
        assertTrue(filter.isIgnoredPath("nested/onlydir/child.txt", false))
        assertFalse(filter.isIgnoredPath("onlydir", false))
        assertFalse(filter.isIgnoredPath("nested/onlydir", false))
    }

    @Test
    fun testDefensiveRuleLimitsPreventResourceExhaustion(@TempDir tempDir: File) {
        val gitignoreFile = File(tempDir, ".gitignore")
        val oversizedLine = "x".repeat(GitIgnoreFilter.MAX_LINE_LENGTH + 100) + ".tmp"
        val excessiveWildcards = "a?".repeat(GitIgnoreFilter.MAX_WILDCARDS_PER_PATTERN + 10)
        val lines = buildList {
            add(oversizedLine)
            add(excessiveWildcards)
            add("valid_first.tmp")
            for (i in 1..GitIgnoreFilter.MAX_RULES_PER_FILE + 50) {
                add("rule_$i.gen")
            }
        }
        gitignoreFile.writeText(lines.joinToString("\n"))

        val filter = GitIgnoreFilter(tempDir, includeDefaults = false)
        assertTrue(filter.loadGitIgnore(gitignoreFile))

        assertTrue(filter.isIgnoredPath("valid_first.tmp", false))
        assertTrue(filter.isIgnoredPath("rule_1.gen", false))
        assertFalse(filter.isIgnoredPath(oversizedLine, false))
        assertFalse(filter.isIgnoredPath("rule_${GitIgnoreFilter.MAX_RULES_PER_FILE + 50}.gen", false))
    }
}
