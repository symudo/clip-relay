package com.symudo.blockclip

import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.net.SocketTimeoutException
import java.nio.charset.StandardCharsets
import java.util.Base64
import java.util.concurrent.atomic.AtomicReference

data class IngestEndpointInfo(
    val protocolVersion: Int,
    val pipeName: String,
    val exePath: String,
    val pid: Long? = null
)

data class IngestPipeEntry(
    val relativePath: String,
    val contentUtf8: String? = null,
    val contentBase64: String? = null
)

data class IngestPipeResponse(
    val ok: Boolean,
    val error: String? = null,
    val itemId: String? = null,
    val title: String? = null,
    val fileCount: Int? = null,
    val totalBytes: Long? = null,
    val estimatedTokens: Long? = null
)

enum class RelayPipeErrorCode {
    ENDPOINT_MISSING,
    EXECUTABLE_NOT_FOUND,
    SPAWN_FAILED,
    INGEST_FAILED,
    READY_TIMEOUT,
    TRANSPORT_ERROR
}

data class PushToRelayResult(
    val ok: Boolean,
    val autoLaunched: Boolean = false,
    val endpointMissing: Boolean = false,
    val response: IngestPipeResponse? = null,
    val errorCode: RelayPipeErrorCode? = null,
    val errorDetail: String? = null
)

object RelayPipeClient {

    fun defaultEndpointFile(
        osName: String = System.getProperty("os.name") ?: "",
        env: Map<String, String> = System.getenv(),
        userHome: String = System.getProperty("user.home") ?: ""
    ): File {
        return if (osName.lowercase().contains("win")) {
            val appData = env["APPDATA"]?.takeIf { it.isNotBlank() }
                ?: File(File(userHome, "AppData"), "Roaming").path
            File(File(appData, "clip-relay"), "ingest-endpoint.json")
        } else {
            val xdg = env["XDG_CONFIG_HOME"]?.takeIf { it.isNotBlank() }
                ?: File(userHome, ".config").path
            File(File(xdg, "clip-relay"), "ingest-endpoint.json")
        }
    }

    fun loadEndpoint(file: File = defaultEndpointFile()): IngestEndpointInfo? {
        if (!file.isFile) return null
        val raw = try {
            file.readText(StandardCharsets.UTF_8)
        } catch (_: IOException) {
            return null
        }
        val pipeName = extractJsonString(raw, "pipeName")?.trim().orEmpty()
        if (pipeName.isEmpty()) return null
        val exePath = extractJsonString(raw, "exePath")?.trim().orEmpty()
        val protocolVersion = extractJsonLong(raw, "protocolVersion")?.toInt() ?: 1
        val pid = extractJsonLong(raw, "pid")
        return IngestEndpointInfo(
            protocolVersion = protocolVersion,
            pipeName = pipeName,
            exePath = exePath,
            pid = pid
        )
    }

    fun buildPingJson(): String = """{"method":"ping"}"""

    fun buildIngestPathsJson(
        paths: List<String>,
        dirtyOverrides: Map<String, String> = emptyMap(),
        title: String? = null,
        source: String = "JetBrains"
    ): String {
        val sb = StringBuilder(256)
        sb.append("""{"method":"ingestPaths","paths":[""")
        paths.forEachIndexed { idx, p ->
            if (idx > 0) sb.append(',')
            sb.append(jsonQuote(p))
        }
        sb.append("""],"dirtyOverrides":{""")
        var first = true
        for ((k, v) in dirtyOverrides) {
            if (!first) sb.append(',')
            first = false
            sb.append(jsonQuote(k)).append(':').append(jsonQuote(v))
        }
        sb.append('}')
        if (!title.isNullOrBlank()) {
            sb.append(""","title":""").append(jsonQuote(title))
        }
        sb.append(""","source":""").append(jsonQuote(source)).append('}')
        return sb.toString()
    }

    fun buildIngestTextJson(
        text: String,
        title: String? = null,
        source: String = "JetBrains"
    ): String {
        val sb = StringBuilder(text.length + 128)
        sb.append("""{"method":"ingestText","text":""").append(jsonQuote(text))
        if (!title.isNullOrBlank()) {
            sb.append(""","title":""").append(jsonQuote(title))
        }
        sb.append(""","source":""").append(jsonQuote(source)).append('}')
        return sb.toString()
    }

    fun buildIngestEntriesJson(
        title: String,
        entries: List<IngestPipeEntry>,
        source: String = "JetBrains"
    ): String {
        val sb = StringBuilder(256)
        sb.append("""{"method":"ingestEntries","title":""").append(jsonQuote(title))
        sb.append(""","entries":[""")
        entries.forEachIndexed { idx, ent ->
            if (idx > 0) sb.append(',')
            sb.append("""{"relativePath":""").append(jsonQuote(ent.relativePath))
            if (ent.contentBase64 != null) {
                sb.append(""","contentBase64":""").append(jsonQuote(ent.contentBase64))
            } else if (ent.contentUtf8 != null) {
                sb.append(""","contentUtf8":""").append(jsonQuote(ent.contentUtf8))
            }
            sb.append('}')
        }
        sb.append("""],"source":""").append(jsonQuote(source)).append('}')
        return sb.toString()
    }

    fun entryFromBytes(relativePath: String, bytes: ByteArray): IngestPipeEntry {
        return IngestPipeEntry(
            relativePath = relativePath,
            contentBase64 = Base64.getEncoder().encodeToString(bytes)
        )
    }

    fun parseResponse(jsonLine: String): IngestPipeResponse {
        val ok = extractJsonBool(jsonLine, "ok") ?: false
        return IngestPipeResponse(
            ok = ok,
            error = extractJsonString(jsonLine, "error"),
            itemId = extractJsonString(jsonLine, "itemId"),
            title = extractJsonString(jsonLine, "title"),
            fileCount = extractJsonLong(jsonLine, "fileCount")?.toInt(),
            totalBytes = extractJsonLong(jsonLine, "totalBytes"),
            estimatedTokens = extractJsonLong(jsonLine, "estimatedTokens")
        )
    }

    const val DEFAULT_REQUEST_TIMEOUT_MS = 30_000L

    internal fun isPipeUnavailableError(e: IOException): Boolean {
        if (e is SocketTimeoutException) return false
        val msg = e.message?.lowercase().orEmpty()
        if (msg.contains("timed out") || msg.contains("empty response")) return false
        return true
    }

    @Throws(IOException::class)
    fun sendRawPipeRequest(pipeName: String, requestJson: String): IngestPipeResponse {
        return sendRawPipeRequest(pipeName, requestJson, DEFAULT_REQUEST_TIMEOUT_MS)
    }

    @Throws(IOException::class)
    fun sendRawPipeRequest(pipeName: String, requestJson: String, timeoutMs: Long): IngestPipeResponse {
        val payload = (requestJson + "\n").toByteArray(StandardCharsets.UTF_8)
        val pipeRef = AtomicReference<RandomAccessFile?>(null)
        val resultRef = AtomicReference<IngestPipeResponse?>(null)
        val errorRef = AtomicReference<Throwable?>(null)

        val worker = Thread({
            try {
                val pipe = RandomAccessFile(pipeName, "rw")
                pipeRef.set(pipe)
                pipe.use { p ->
                    p.write(payload)
                    val lineBytes = ByteArrayOutputStream(256)
                    val chunk = ByteArray(4096)
                    while (true) {
                        val n = p.read(chunk)
                        if (n <= 0) break
                        var nlIdx = -1
                        for (i in 0 until n) {
                            if (chunk[i] == '\n'.code.toByte()) {
                                nlIdx = i
                                break
                            }
                        }
                        if (nlIdx >= 0) {
                            lineBytes.write(chunk, 0, nlIdx)
                            break
                        }
                        lineBytes.write(chunk, 0, n)
                    }
                    val text = lineBytes.toString(StandardCharsets.UTF_8.name()).trim()
                    if (text.isEmpty()) {
                        throw IOException("Empty response from ClipRelay pipe")
                    }
                    resultRef.set(parseResponse(text))
                }
            } catch (t: Throwable) {
                errorRef.set(t)
            } finally {
                pipeRef.set(null)
            }
        }, "cliprelay-pipe-io").apply {
            isDaemon = true
            start()
        }

        val effectiveTimeout = timeoutMs.coerceAtLeast(1L)
        try {
            worker.join(effectiveTimeout)
        } catch (ie: InterruptedException) {
            Thread.currentThread().interrupt()
            try {
                pipeRef.getAndSet(null)?.close()
            } catch (_: Exception) {
            }
            worker.interrupt()
            throw IOException("ClipRelay pipe request interrupted", ie)
        }

        if (worker.isAlive) {
            try {
                pipeRef.getAndSet(null)?.close()
            } catch (_: Exception) {
            }
            worker.interrupt()
            throw SocketTimeoutException("ClipRelay pipe request timed out after ${effectiveTimeout}ms")
        }

        errorRef.get()?.let { err ->
            when (err) {
                is IOException -> throw err
                is Error -> throw err
                else -> throw IOException(err.message ?: err.javaClass.simpleName, err)
            }
        }
        return resultRef.get() ?: throw IOException("Empty response from ClipRelay pipe")
    }

    fun pushWithAutoStart(
        requestJson: String,
        endpointFile: File = defaultEndpointFile(),
        launchWaitMs: Long = 4500L,
        pollIntervalMs: Long = 150L,
        transport: (String, String) -> IngestPipeResponse = ::sendRawPipeRequest,
        spawnApp: (String) -> Unit = { exePath ->
            ProcessBuilder(exePath, "--tray").start()
        }
    ): PushToRelayResult {
        val endpoint = loadEndpoint(endpointFile)
            ?: return PushToRelayResult(
                ok = false,
                endpointMissing = true,
                errorCode = RelayPipeErrorCode.ENDPOINT_MISSING
            )

        try {
            val resp = transport(endpoint.pipeName, requestJson)
            return if (resp.ok) {
                PushToRelayResult(ok = true, autoLaunched = false, response = resp)
            } else {
                PushToRelayResult(
                    ok = false,
                    response = resp,
                    errorCode = RelayPipeErrorCode.INGEST_FAILED,
                    errorDetail = resp.error?.takeIf { it.isNotBlank() }
                )
            }
        } catch (e: IOException) {
            if (!isPipeUnavailableError(e)) {
                return PushToRelayResult(
                    ok = false,
                    errorCode = RelayPipeErrorCode.TRANSPORT_ERROR,
                    errorDetail = e.message ?: e.javaClass.simpleName
                )
            }
            // Pipe unavailable -> fall through to silent auto-launch
        } catch (e: Exception) {
            return PushToRelayResult(
                ok = false,
                errorCode = RelayPipeErrorCode.TRANSPORT_ERROR,
                errorDetail = e.message ?: e.javaClass.simpleName
            )
        }

        if (endpoint.exePath.isBlank() || !File(endpoint.exePath).isFile) {
            return PushToRelayResult(
                ok = false,
                endpointMissing = true,
                errorCode = RelayPipeErrorCode.EXECUTABLE_NOT_FOUND
            )
        }

        try {
            spawnApp(endpoint.exePath)
        } catch (e: Exception) {
            return PushToRelayResult(
                ok = false,
                errorCode = RelayPipeErrorCode.SPAWN_FAILED,
                errorDetail = e.message ?: e.javaClass.simpleName
            )
        }

        val deadline = System.currentTimeMillis() + launchWaitMs
        var readyPipeName: String? = null
        while (System.currentTimeMillis() < deadline) {
            try {
                Thread.sleep(pollIntervalMs)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
                break
            }
            val latest = loadEndpoint(endpointFile) ?: endpoint
            try {
                val pong = transport(latest.pipeName, buildPingJson())
                if (pong.ok) {
                    readyPipeName = latest.pipeName
                    break
                }
            } catch (_: IOException) {
                // keep waiting until deadline
            } catch (e: Exception) {
                return PushToRelayResult(
                    ok = false,
                    autoLaunched = true,
                    errorCode = RelayPipeErrorCode.TRANSPORT_ERROR,
                    errorDetail = e.message ?: e.javaClass.simpleName
                )
            }
        }

        if (readyPipeName == null) {
            return PushToRelayResult(
                ok = false,
                autoLaunched = true,
                errorCode = RelayPipeErrorCode.READY_TIMEOUT
            )
        }

        return try {
            val resp = transport(readyPipeName, requestJson)
            if (resp.ok) {
                PushToRelayResult(ok = true, autoLaunched = true, response = resp)
            } else {
                PushToRelayResult(
                    ok = false,
                    autoLaunched = true,
                    response = resp,
                    errorCode = RelayPipeErrorCode.INGEST_FAILED,
                    errorDetail = resp.error?.takeIf { it.isNotBlank() }
                )
            }
        } catch (e: Exception) {
            PushToRelayResult(
                ok = false,
                autoLaunched = true,
                errorCode = RelayPipeErrorCode.TRANSPORT_ERROR,
                errorDetail = e.message ?: e.javaClass.simpleName
            )
        }
    }

    internal fun jsonQuote(s: String): String {
        val sb = StringBuilder(s.length + 2)
        sb.append('"')
        for (ch in s) {
            when (ch) {
                '"' -> sb.append("\\\"")
                '\\' -> sb.append("\\\\")
                '\b' -> sb.append("\\b")
                '\u000C' -> sb.append("\\f")
                '\n' -> sb.append("\\n")
                '\r' -> sb.append("\\r")
                '\t' -> sb.append("\\t")
                else -> {
                    if (ch.code < 0x20) {
                        sb.append(String.format("\\u%04x", ch.code))
                    } else {
                        sb.append(ch)
                    }
                }
            }
        }
        sb.append('"')
        return sb.toString()
    }

    private fun findKeyColon(json: String, key: String): Int {
        val needle = "\"$key\""
        var i = 0
        var inStr = false
        var escape = false
        while (i < json.length) {
            val ch = json[i]
            if (inStr) {
                if (escape) {
                    escape = false
                } else if (ch == '\\') {
                    escape = true
                } else if (ch == '"') {
                    inStr = false
                }
                i++
                continue
            }
            if (ch == '"') {
                if (json.regionMatches(i, needle, 0, needle.length)) {
                    var j = i + needle.length
                    while (j < json.length && json[j].isWhitespace()) j++
                    if (j < json.length && json[j] == ':') {
                        return j + 1
                    }
                }
                inStr = true
            }
            i++
        }
        return -1
    }

    internal fun extractJsonString(json: String, key: String): String? {
        var i = findKeyColon(json, key)
        if (i < 0) return null
        while (i < json.length && json[i].isWhitespace()) i++
        if (i >= json.length || json[i] != '"') return null
        i++
        val sb = StringBuilder()
        while (i < json.length) {
            val ch = json[i++]
            if (ch == '"') return sb.toString()
            if (ch == '\\' && i < json.length) {
                when (val esc = json[i++]) {
                    '"' -> sb.append('"')
                    '\\' -> sb.append('\\')
                    '/' -> sb.append('/')
                    'b' -> sb.append('\b')
                    'f' -> sb.append('\u000C')
                    'n' -> sb.append('\n')
                    'r' -> sb.append('\r')
                    't' -> sb.append('\t')
                    'u' -> {
                        if (i + 4 <= json.length) {
                            val hex = json.substring(i, i + 4)
                            hex.toIntOrNull(16)?.let { sb.append(it.toChar()) }
                            i += 4
                        }
                    }
                    else -> sb.append(esc)
                }
            } else {
                sb.append(ch)
            }
        }
        return null
    }

    internal fun extractJsonBool(json: String, key: String): Boolean? {
        var i = findKeyColon(json, key)
        if (i < 0) return null
        while (i < json.length && json[i].isWhitespace()) i++
        return when {
            json.regionMatches(i, "true", 0, 4) -> true
            json.regionMatches(i, "false", 0, 5) -> false
            else -> null
        }
    }

    internal fun extractJsonLong(json: String, key: String): Long? {
        var i = findKeyColon(json, key)
        if (i < 0) return null
        while (i < json.length && json[i].isWhitespace()) i++
        val start = i
        if (i < json.length && json[i] == '-') i++
        while (i < json.length && json[i].isDigit()) i++
        if (i == start) return null
        return json.substring(start, i).toLongOrNull()
    }
}
