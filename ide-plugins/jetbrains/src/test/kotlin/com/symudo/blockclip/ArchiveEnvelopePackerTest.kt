package com.symudo.blockclip

import org.junit.jupiter.api.Assertions.assertArrayEquals
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import java.io.ByteArrayInputStream
import java.nio.charset.StandardCharsets
import java.util.Base64
import java.util.zip.ZipInputStream

class ArchiveEnvelopePackerTest {

    @Test
    fun `packs code, PNG image, and PDF into lossless CR-ARCHIVE-V1 envelope with valid SHA-256`() {
        val codeBytes = "export const version = 1\n".toByteArray(StandardCharsets.UTF_8)
        val pngBytes = byteArrayOf(0x89.toByte(), 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 1, 2, 3)
        val pdfBytes = "%PDF-1.7\nhello\n%%EOF\n".toByteArray(StandardCharsets.UTF_8)

        val output = ArchiveEnvelopePacker.packToEnvelope(
            listOf(
                ArchivePackEntry("src/index.ts", codeBytes),
                ArchivePackEntry("assets/screen.png", pngBytes, isMedia = true),
                ArchivePackEntry("docs/spec.pdf", pdfBytes, isMedia = true)
            ),
            "demo_project"
        )

        assertEquals("demo_project.zip", output.archiveName)
        assertEquals(3, output.fileCount)
        assertEquals(2, output.mediaCount)
        assertTrue(output.envelopeText.startsWith(ArchiveEnvelopePacker.START_MARKER))
        assertTrue(output.envelopeText.endsWith(ArchiveEnvelopePacker.END_MARKER))

        val lines = output.envelopeText.lines()
        assertEquals(4, lines.size)
        assertTrue(lines[1].contains("\"v\":1"))
        assertTrue(lines[1].contains("\"sha256\":\"${output.sha256}\""))
        assertTrue(lines[1].contains("\"rawSize\":${output.zipBytes.size}"))

        val decodedZip = Base64.getDecoder().decode(lines[2])
        assertEquals(output.sha256, ArchiveEnvelopePacker.sha256Hex(decodedZip))

        val extracted = linkedMapOf<String, ByteArray>()
        ZipInputStream(ByteArrayInputStream(decodedZip)).use { zis ->
            var entry = zis.nextEntry
            while (entry != null) {
                extracted[entry.name] = zis.readBytes()
                entry = zis.nextEntry
            }
        }

        assertArrayEquals(codeBytes, extracted["src/index.ts"])
        assertArrayEquals(pngBytes, extracted["assets/screen.png"])
        assertArrayEquals(pdfBytes, extracted["docs/spec.pdf"])
    }

    @Test
    fun `sanitizes path traversal and Windows drive prefixes`() {
        assertEquals("src/app.kt", ArchiveEnvelopePacker.normalizeRelativePath("C:\\src\\foo\\..\\app.kt"))
        assertEquals("a/b.txt", ArchiveEnvelopePacker.normalizeRelativePath("../../a/./b.txt"))
    }

    @Test
    fun `verifies cross-language golden CR-ARCHIVE-V1 vector produced by Rust`() {
        val vectorFile = java.io.File("../../protocol/vectors/golden-archive.txt")
        if (!vectorFile.exists()) return
        val lines = vectorFile.readText(StandardCharsets.UTF_8).trim().lines()
        assertEquals(ArchiveEnvelopePacker.START_MARKER, lines.first())
        assertEquals(ArchiveEnvelopePacker.END_MARKER, lines.last())
        val zipBytes = Base64.getDecoder().decode(lines[2])
        val sha = ArchiveEnvelopePacker.sha256Hex(zipBytes)
        assertTrue(lines[1].contains("\"sha256\":\"$sha\""))

        val names = linkedSetOf<String>()
        ZipInputStream(ByteArrayInputStream(zipBytes)).use { zis ->
            var entry = zis.nextEntry
            while (entry != null) {
                names.add(entry.name)
                entry = zis.nextEntry
            }
        }
        assertTrue(names.contains("src/hello.ts"))
        assertTrue(names.contains("中文目录/说明.md"))
        assertTrue(names.contains("assets/dot.png"))
        assertTrue(names.contains("docs/guide.pdf"))
    }
}
