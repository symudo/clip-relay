package com.symudo.blockclip

import java.io.ByteArrayOutputStream
import java.nio.charset.StandardCharsets
import java.security.MessageDigest
import java.util.Base64
import java.util.Locale
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream

data class ArchivePackEntry(
    val relativePath: String,
    val bytes: ByteArray,
    val isMedia: Boolean = false
)

data class ArchiveEnvelopeOutput(
    val envelopeText: String,
    val archiveName: String,
    val zipBytes: ByteArray,
    val sha256: String,
    val fileCount: Int,
    val mediaCount: Int
)

object ArchiveEnvelopePacker {
    const val START_MARKER = "<<<CLIP-RELAY-ARCHIVE-V1>>>"
    const val END_MARKER = "<<<END-CLIP-RELAY-ARCHIVE-V1>>>"

    private val MEDIA_EXTS = setOf(
        "png", "jpg", "jpeg", "gif", "webp", "avif", "bmp", "ico", "svg",
        "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
        "zip", "rar", "7z", "gz", "tar", "mp3", "wav", "mp4", "webm", "mov",
        "woff", "woff2", "ttf", "otf", "wasm", "class", "jar", "db", "sqlite"
    )

    fun normalizeRelativePath(raw: String): String {
        val cleaned = raw.trim().replace('\\', '/').replace(Regex("^[a-zA-Z]:/+"), "")
        val segments = mutableListOf<String>()
        for (seg in cleaned.split('/')) {
            val s = seg.trim()
            if (s.isEmpty() || s == ".") continue
            if (s == "..") {
                if (segments.isNotEmpty()) segments.removeAt(segments.lastIndex)
                continue
            }
            val safe = s.replace(Regex("[\\u0000-\\u001F<>:\"|?*]"), "_")
            if (safe.isNotEmpty() && safe != "." && safe != "..") {
                segments.add(safe)
            }
        }
        return segments.joinToString("/")
    }

    fun isMediaOrBinaryPath(relPath: String): Boolean {
        val base = relPath.substringAfterLast('/').lowercase()
        val ext = base.substringAfterLast('.', "")
        return ext in MEDIA_EXTS
    }

    fun sha256Hex(bytes: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
        val sb = StringBuilder(digest.size * 2)
        for (b in digest) {
            sb.append(String.format("%02x", b))
        }
        return sb.toString()
    }

    fun escapeJson(raw: String): String {
        val sb = StringBuilder(raw.length + 8)
        for (ch in raw) {
            when {
                ch == '\\' -> sb.append("\\\\")
                ch == '"' -> sb.append("\\\"")
                ch == '\n' -> sb.append("\\n")
                ch == '\r' -> sb.append("\\r")
                ch == '\t' -> sb.append("\\t")
                ch.code < 0x20 -> sb.append(String.format("\\u%04x", ch.code))
                else -> sb.append(ch)
            }
        }
        return sb.toString()
    }

    private fun makeUniquePath(cleanPath: String, seen: MutableSet<String>): String {
        if (seen.add(cleanPath)) return cleanPath
        val slash = cleanPath.lastIndexOf('/')
        val dir = if (slash >= 0) cleanPath.substring(0, slash) else ""
        val file = if (slash >= 0) cleanPath.substring(slash + 1) else cleanPath
        val dot = file.lastIndexOf('.')
        val stem = if (dot > 0) file.substring(0, dot) else file
        val ext = if (dot > 0) file.substring(dot) else ""
        for (i in 2..9999) {
            val candidateFile = "${stem}_$i$ext"
            val candidate = if (dir.isNotEmpty()) "$dir/$candidateFile" else candidateFile
            if (seen.add(candidate)) return candidate
        }
        return cleanPath
    }

    fun packToEnvelope(
        entries: List<ArchivePackEntry>,
        archiveName: String,
        onEntry: (() -> Unit)? = null
    ): ArchiveEnvelopeOutput {
        val baos = ByteArrayOutputStream()
        val seen = HashSet<String>()
        var fileCount = 0
        var mediaCount = 0

        ZipOutputStream(baos, StandardCharsets.UTF_8).use { zos ->
            for (entry in entries) {
                onEntry?.invoke()
                val cleanPath = normalizeRelativePath(entry.relativePath)
                if (cleanPath.isEmpty()) continue
                val uniquePath = makeUniquePath(cleanPath, seen)
                val ze = ZipEntry(uniquePath)
                zos.putNextEntry(ze)
                zos.write(entry.bytes)
                zos.closeEntry()
                fileCount++
                if (entry.isMedia || isMediaOrBinaryPath(uniquePath) || MarkdownFormatter.isBinaryBytes(entry.bytes)) {
                    mediaCount++
                }
            }
        }

        val zipBytes = baos.toByteArray()
        val sha256 = sha256Hex(zipBytes)
        val id = sha256.substring(0, 16)
        val safeName = if (archiveName.lowercase().endsWith(".zip")) archiveName else "$archiveName.zip"
        val headerJson =
            """{"v":1,"id":"${escapeJson(id)}","name":"${escapeJson(safeName)}","part":1,"total":1,"rawSize":${zipBytes.size},"sha256":"$sha256","files":$fileCount,"mediaCount":$mediaCount}"""
        val b64 = Base64.getEncoder().encodeToString(zipBytes)
        val envelope = "$START_MARKER\n$headerJson\n$b64\n$END_MARKER"

        return ArchiveEnvelopeOutput(
            envelopeText = envelope,
            archiveName = safeName,
            zipBytes = zipBytes,
            sha256 = sha256,
            fileCount = fileCount,
            mediaCount = mediaCount
        )
    }

    fun formatBytes(bytes: Long): String {
        if (bytes <= 0) return "0 B"
        val units = arrayOf("B", "KB", "MB", "GB")
        var v = bytes.toDouble()
        var idx = 0
        while (v >= 1024.0 && idx < units.lastIndex) {
            v /= 1024.0
            idx++
        }
        return if (idx == 0) "$bytes B" else String.format(Locale.ROOT, "%.2f %s", v, units[idx])
    }
}
