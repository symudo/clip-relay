package com.symudo.blockclip

import java.nio.charset.StandardCharsets

sealed class BuiltStackEntry {
    abstract val relativePath: String

    data class Bytes(
        override val relativePath: String,
        val bytes: ByteArray
    ) : BuiltStackEntry() {
        override fun equals(other: Any?): Boolean {
            if (this === other) return true
            if (other !is Bytes) return false
            return relativePath == other.relativePath && bytes.contentEquals(other.bytes)
        }

        override fun hashCode(): Int {
            return 31 * relativePath.hashCode() + bytes.contentHashCode()
        }
    }

    data class Text(
        override val relativePath: String,
        val text: String
    ) : BuiltStackEntry()
}

data class StackBuildResult(
    val entries: List<BuiltStackEntry>,
    val sizeLimitExceeded: Boolean = false
)

object StackEntryBuilder {

    fun formatSnippetHeader(relPath: String, lineRange: String): String {
        val fileName = relPath.substringAfterLast('/')
        val lowerName = fileName.lowercase()
        val ext = fileName.substringAfterLast('.', "").lowercase()
        if (lowerName == "dockerfile" || lowerName == "makefile" || lowerName == "gnumakefile") {
            return "# Snippet ($lineRange)\n"
        }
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

    fun buildEntries(
        items: List<ClipItem>,
        rawScanLimit: Long = Long.MAX_VALUE,
        enforceLimit: Boolean = false,
        onItem: (() -> Unit)? = null,
        readWholeFile: (ClipItem, Long) -> ByteArray? = { item, remaining ->
            CopyAsArchiveAction.readBytesDirtyFirst(item.file, remaining)
        }
    ): StackBuildResult {
        var runningBytes = 0L
        val wholeFiles = LinkedHashMap<String, ByteArray>()
        val snippets = LinkedHashMap<String, MutableList<String>>()

        for (item in items) {
            onItem?.invoke()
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
                val bytes = readWholeFile(item, remaining)
                if (bytes === CopyAsArchiveAction.SIZE_LIMIT_EXCEEDED) {
                    return StackBuildResult(emptyList(), sizeLimitExceeded = true)
                }
                if (bytes == null) continue
                runningBytes = effectiveRunning + bytes.size
                wholeFiles[rel] = bytes
            }
            if (enforceLimit && runningBytes > rawScanLimit) {
                return StackBuildResult(emptyList(), sizeLimitExceeded = true)
            }
        }

        val entries = mutableListOf<BuiltStackEntry>()
        for ((rel, bytes) in wholeFiles) {
            entries.add(BuiltStackEntry.Bytes(rel, bytes))
        }
        for ((rel, parts) in snippets) {
            if (!wholeFiles.containsKey(rel)) {
                entries.add(BuiltStackEntry.Text(rel, parts.joinToString("\n\n")))
            }
        }
        return StackBuildResult(entries, sizeLimitExceeded = false)
    }

    fun toArchivePackEntries(entries: List<BuiltStackEntry>): List<ArchivePackEntry> {
        return entries.map { entry ->
            when (entry) {
                is BuiltStackEntry.Bytes -> ArchivePackEntry(entry.relativePath, entry.bytes)
                is BuiltStackEntry.Text -> ArchivePackEntry(
                    entry.relativePath,
                    entry.text.toByteArray(StandardCharsets.UTF_8)
                )
            }
        }
    }

    fun toIngestPipeEntries(entries: List<BuiltStackEntry>): List<IngestPipeEntry> {
        return entries.map { entry ->
            when (entry) {
                is BuiltStackEntry.Bytes -> RelayPipeClient.entryFromBytes(entry.relativePath, entry.bytes)
                is BuiltStackEntry.Text -> IngestPipeEntry(
                    relativePath = entry.relativePath,
                    contentUtf8 = entry.text
                )
            }
        }
    }
}
