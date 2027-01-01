package com.symudo.blockclip

import com.intellij.openapi.vfs.VirtualFile
import org.junit.jupiter.api.Assertions.assertArrayEquals
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import java.io.InputStream
import java.io.OutputStream
import java.nio.charset.StandardCharsets
import java.util.Base64

class StackEntryBuilderTest {

    private class StubVirtualFile(
        private val fileName: String
    ) : VirtualFile() {
        override fun getName(): String = fileName
        override fun getFileSystem() = throw UnsupportedOperationException()
        override fun getPath(): String = "/project/$fileName"
        override fun isWritable(): Boolean = false
        override fun isDirectory(): Boolean = false
        override fun isValid(): Boolean = true
        override fun getParent(): VirtualFile? = null
        override fun getChildren(): Array<VirtualFile> = emptyArray()
        override fun getOutputStream(requestor: Any?, newModificationStamp: Long, newTimeStamp: Long): OutputStream =
            throw UnsupportedOperationException()
        override fun contentsToByteArray(): ByteArray = ByteArray(0)
        override fun getTimeStamp(): Long = 0
        override fun getLength(): Long = 0
        override fun refresh(asynchronous: Boolean, recursive: Boolean, postRunnable: Runnable?) {}
        override fun getInputStream(): InputStream = throw UnsupportedOperationException()
        override fun getExtension(): String = fileName.substringAfterLast('.', "")
    }

    @Test
    fun mergesThreeTypeScriptSnippetsWithLanguageAwareHeaders() {
        val vf = StubVirtualFile("service.ts")
        val items = listOf(
            ClipItem(
                file = vf,
                relativePath = "src/service.ts",
                language = "typescript",
                isSnippet = true,
                lineRange = "lines 1-3",
                snippetContent = "export const a = 1"
            ),
            ClipItem(
                file = vf,
                relativePath = """src\service.ts""",
                language = "typescript",
                isSnippet = true,
                lineRange = "lines 10-12",
                snippetContent = "export const b = 2"
            ),
            ClipItem(
                file = vf,
                relativePath = "./src/service.ts",
                language = "typescript",
                isSnippet = true,
                lineRange = "lines 20-25",
                snippetContent = "export const c = 3"
            )
        )

        val res = StackEntryBuilder.buildEntries(items = items) { _, _ -> null }
        assertFalse(res.sizeLimitExceeded)
        assertEquals(1, res.entries.size)
        val entry = res.entries[0] as BuiltStackEntry.Text
        assertEquals("src/service.ts", entry.relativePath)
        val expected = listOf(
            "// Snippet (lines 1-3)\nexport const a = 1",
            "// Snippet (lines 10-12)\nexport const b = 2",
            "// Snippet (lines 20-25)\nexport const c = 3"
        ).joinToString("\n\n")
        assertEquals(expected, entry.text)

        val pipeEntries = StackEntryBuilder.toIngestPipeEntries(res.entries)
        assertEquals(1, pipeEntries.size)
        assertEquals("src/service.ts", pipeEntries[0].relativePath)
        assertEquals(expected, pipeEntries[0].contentUtf8)
        assertNull(pipeEntries[0].contentBase64)
    }

    @Test
    fun mergesJsonSnippetsWithoutCommentHeaders() {
        val vf = StubVirtualFile("config.json")
        val items = listOf(
            ClipItem(
                file = vf,
                relativePath = "config.json",
                language = "json",
                isSnippet = true,
                lineRange = "lines 1-3",
                snippetContent = """{"a": 1}"""
            ),
            ClipItem(
                file = vf,
                relativePath = "config.json",
                language = "json",
                isSnippet = true,
                lineRange = "lines 5-7",
                snippetContent = """{"b": 2}"""
            )
        )

        val res = StackEntryBuilder.buildEntries(items = items) { _, _ -> null }
        assertEquals(1, res.entries.size)
        val entry = res.entries[0] as BuiltStackEntry.Text
        assertEquals("{\"a\": 1}\n\n{\"b\": 2}", entry.text)
        assertFalse(entry.text.contains("//"))
        assertFalse(entry.text.contains("/*"))
    }

    @Test
    fun formatsLanguageAwareCommentHeadersForPythonYamlAndHtml() {
        assertEquals("# Snippet (lines 1-5)\n", StackEntryBuilder.formatSnippetHeader("scripts/app.py", "lines 1-5"))
        assertEquals("# Snippet (lines 10-20)\n", StackEntryBuilder.formatSnippetHeader(".github/ci.yaml", "lines 10-20"))
        assertEquals("# Snippet (lines 3-4)\n", StackEntryBuilder.formatSnippetHeader("deploy.yml", "lines 3-4"))
        assertEquals("<!-- Snippet (lines 2-8) -->\n", StackEntryBuilder.formatSnippetHeader("web/index.html", "lines 2-8"))
        assertEquals("", StackEntryBuilder.formatSnippetHeader("config.json", "lines 1-4"))
        assertEquals("", StackEntryBuilder.formatSnippetHeader("CONFIG.JSON", "lines 1-4"))
    }

    @Test
    fun givesWholeFilePrecedenceOverEarlierAndLaterSnippets() {
        val vf = StubVirtualFile("app.ts")
        val rawBytes = byteArrayOf(0xEF.toByte(), 0xBB.toByte(), 0xBF.toByte()) +
            "const full = true;\r\n".toByteArray(StandardCharsets.UTF_8)

        val items = listOf(
            ClipItem(
                file = vf,
                relativePath = "src/app.ts",
                language = "typescript",
                isSnippet = true,
                lineRange = "lines 1-2",
                snippetContent = "const before = 1"
            ),
            ClipItem(
                file = vf,
                relativePath = """src\app.ts""",
                language = "typescript",
                isSnippet = false
            ),
            ClipItem(
                file = vf,
                relativePath = "./src/app.ts",
                language = "typescript",
                isSnippet = true,
                lineRange = "lines 10-12",
                snippetContent = "const after = 2"
            )
        )

        val res = StackEntryBuilder.buildEntries(items = items) { _, _ -> rawBytes }
        assertFalse(res.sizeLimitExceeded)
        assertEquals(1, res.entries.size)
        val entry = res.entries[0] as BuiltStackEntry.Bytes
        assertEquals("src/app.ts", entry.relativePath)
        assertArrayEquals(rawBytes, entry.bytes)

        val pipeEntries = StackEntryBuilder.toIngestPipeEntries(res.entries)
        assertEquals(1, pipeEntries.size)
        assertNull(pipeEntries[0].contentUtf8)
        assertEquals(Base64.getEncoder().encodeToString(rawBytes), pipeEntries[0].contentBase64)

        val packEntries = StackEntryBuilder.toArchivePackEntries(res.entries)
        assertEquals(1, packEntries.size)
        assertArrayEquals(rawBytes, packEntries[0].bytes)
    }

    @Test
    fun enforcesSizeLimitWhenConfigured() {
        val vf = StubVirtualFile("big.txt")
        val items = listOf(
            ClipItem(
                file = vf,
                relativePath = "big.txt",
                language = "text",
                isSnippet = true,
                snippetContent = "x".repeat(64)
            )
        )

        val res = StackEntryBuilder.buildEntries(
            items = items,
            rawScanLimit = 16L,
            enforceLimit = true
        ) { _, _ -> null }
        assertTrue(res.sizeLimitExceeded)
        assertTrue(res.entries.isEmpty())
    }
}
