package com.symudo.blockclip

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import java.io.File
import java.io.IOException
import java.net.SocketTimeoutException
import java.nio.file.Files

class RelayPipeClientTest {

    @Test
    fun loadsEndpointAndParsesResponseJson() {
        val dir = Files.createTempDirectory("cliprelay-jb-ep").toFile()
        try {
            val epFile = File(dir, "ingest-endpoint.json")
            assertNull(RelayPipeClient.loadEndpoint(epFile))

            epFile.writeText(
                """
                {
                  "protocolVersion": 1,
                  "pipeName": "\\\\.\\pipe\\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001",
                  "exePath": "C:\\Tools\\clip-relay.exe",
                  "pid": 2026
                }
                """.trimIndent()
            )
            val ep = RelayPipeClient.loadEndpoint(epFile)
            assertNotNull(ep)
            assertEquals(1, ep!!.protocolVersion)
            assertEquals("""\\.\pipe\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001""", ep.pipeName)
            assertEquals("""C:\Tools\clip-relay.exe""", ep.exePath)
            assertEquals(2026L, ep.pid)

            val resp = RelayPipeClient.parseResponse(
                """{"ok":true,"itemId":"abc-1","title":"demo.zip","fileCount":5,"totalBytes":4096,"estimatedTokens":1280}"""
            )
            assertTrue(resp.ok)
            assertEquals("abc-1", resp.itemId)
            assertEquals("demo.zip", resp.title)
            assertEquals(5, resp.fileCount)
            assertEquals(4096L, resp.totalBytes)
            assertEquals(1280L, resp.estimatedTokens)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun escapesPathsAndSupportsAutoLaunchRetry() {
        val dir = Files.createTempDirectory("cliprelay-jb-auto").toFile()
        try {
            val fakeExe = File(dir, "clip-relay.exe").apply { writeText("stub") }
            val epFile = File(dir, "ingest-endpoint.json")
            epFile.writeText(
                """{"protocolVersion":1,"pipeName":"\\\\.\\pipe\\test_pipe","exePath":${RelayPipeClient.jsonQuote(fakeExe.absolutePath)},"pid":99}"""
            )

            var launched = false
            var attempts = 0
            val reqJson = RelayPipeClient.buildIngestPathsJson(
                paths = listOf("""C:\src\Main.kt"""),
                dirtyOverrides = mapOf("""C:\src\Main.kt""" to "fun main() {\n\tprintln(\"hi\")\n}"),
                title = "Main.kt"
            )
            assertTrue(reqJson.contains(""""method":"ingestPaths""""))
            assertTrue(reqJson.contains("""C:\\src\\Main.kt"""))

            val res = RelayPipeClient.pushWithAutoStart(
                requestJson = reqJson,
                endpointFile = epFile,
                launchWaitMs = 1500L,
                pollIntervalMs = 20L,
                transport = { _, body ->
                    attempts++
                    if (!launched) {
                        throw IOException("pipe not listening yet")
                    }
                    if (body.contains(""""method":"ping"""")) {
                        IngestPipeResponse(ok = true)
                    } else {
                        IngestPipeResponse(ok = true, itemId = "item-9", title = "Main.kt", fileCount = 1)
                    }
                },
                spawnApp = { exe ->
                    assertEquals(fakeExe.absolutePath, exe)
                    launched = true
                }
            )
            assertTrue(res.ok)
            assertTrue(res.autoLaunched)
            assertEquals("item-9", res.response?.itemId)
            assertTrue(attempts >= 3)

            val missing = RelayPipeClient.pushWithAutoStart(
                requestJson = reqJson,
                endpointFile = File(dir, "missing.json")
            )
            assertFalse(missing.ok)
            assertTrue(missing.endpointMissing)
            assertEquals(RelayPipeErrorCode.ENDPOINT_MISSING, missing.errorCode)
            assertNull(missing.errorDetail)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun returnsTypedErrorCodesForAllFailurePaths() {
        val dir = Files.createTempDirectory("cliprelay-jb-errors").toFile()
        try {
            val reqJson = RelayPipeClient.buildIngestTextJson(text = "hello", title = "hello.txt")

            // 1. ENDPOINT_MISSING
            val endpointMissing = RelayPipeClient.pushWithAutoStart(
                requestJson = reqJson,
                endpointFile = File(dir, "nope.json")
            )
            assertFalse(endpointMissing.ok)
            assertTrue(endpointMissing.endpointMissing)
            assertEquals(RelayPipeErrorCode.ENDPOINT_MISSING, endpointMissing.errorCode)
            assertNull(endpointMissing.errorDetail)

            // 2. EXECUTABLE_NOT_FOUND
            val missingExeEp = File(dir, "missing-exe.json").apply {
                writeText(
                    """{"protocolVersion":1,"pipeName":"\\\\.\\pipe\\test_pipe","exePath":${RelayPipeClient.jsonQuote(File(dir, "absent").absolutePath)},"pid":99}"""
                )
            }
            val exeNotFound = RelayPipeClient.pushWithAutoStart(
                requestJson = reqJson,
                endpointFile = missingExeEp,
                transport = { _, _ -> throw IOException("pipe unavailable") }
            )
            assertFalse(exeNotFound.ok)
            assertTrue(exeNotFound.endpointMissing)
            assertEquals(RelayPipeErrorCode.EXECUTABLE_NOT_FOUND, exeNotFound.errorCode)
            assertNull(exeNotFound.errorDetail)

            val fakeExe = File(dir, "clip-relay-bin").apply { writeText("stub") }
            val epFile = File(dir, "valid-endpoint.json").apply {
                writeText(
                    """{"protocolVersion":1,"pipeName":"\\\\.\\pipe\\test_pipe","exePath":${RelayPipeClient.jsonQuote(fakeExe.absolutePath)},"pid":99}"""
                )
            }

            // 3. SPAWN_FAILED
            val spawnFailed = RelayPipeClient.pushWithAutoStart(
                requestJson = reqJson,
                endpointFile = epFile,
                transport = { _, _ -> throw IOException("pipe unavailable") },
                spawnApp = { throw IllegalStateException("spawn denied") }
            )
            assertFalse(spawnFailed.ok)
            assertEquals(RelayPipeErrorCode.SPAWN_FAILED, spawnFailed.errorCode)
            assertEquals("spawn denied", spawnFailed.errorDetail)

            // 4. INGEST_FAILED (with and without server detail)
            val ingestWithDetail = RelayPipeClient.pushWithAutoStart(
                requestJson = reqJson,
                endpointFile = epFile,
                transport = { _, _ -> IngestPipeResponse(ok = false, error = "database locked") }
            )
            assertFalse(ingestWithDetail.ok)
            assertEquals(RelayPipeErrorCode.INGEST_FAILED, ingestWithDetail.errorCode)
            assertEquals("database locked", ingestWithDetail.errorDetail)

            val ingestWithoutDetail = RelayPipeClient.pushWithAutoStart(
                requestJson = reqJson,
                endpointFile = epFile,
                transport = { _, _ -> IngestPipeResponse(ok = false) }
            )
            assertFalse(ingestWithoutDetail.ok)
            assertEquals(RelayPipeErrorCode.INGEST_FAILED, ingestWithoutDetail.errorCode)
            assertNull(ingestWithoutDetail.errorDetail)

            // 5. READY_TIMEOUT
            val readyTimeout = RelayPipeClient.pushWithAutoStart(
                requestJson = reqJson,
                endpointFile = epFile,
                launchWaitMs = 60L,
                pollIntervalMs = 15L,
                transport = { _, _ -> throw IOException("still starting") },
                spawnApp = { /* no-op */ }
            )
            assertFalse(readyTimeout.ok)
            assertTrue(readyTimeout.autoLaunched)
            assertEquals(RelayPipeErrorCode.READY_TIMEOUT, readyTimeout.errorCode)
            assertNull(readyTimeout.errorDetail)

            // 6. TRANSPORT_ERROR
            val transportError = RelayPipeClient.pushWithAutoStart(
                requestJson = reqJson,
                endpointFile = epFile,
                transport = { _, _ -> throw IllegalArgumentException("corrupt frame") }
            )
            assertFalse(transportError.ok)
            assertEquals(RelayPipeErrorCode.TRANSPORT_ERROR, transportError.errorCode)
            assertEquals("corrupt frame", transportError.errorDetail)
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun returnsTransportErrorInsteadOfReadyTimeoutWhenPostPingRequestFails() {
        val dir = Files.createTempDirectory("cliprelay-jb-postping").toFile()
        try {
            val fakeExe = File(dir, "clip-relay-bin").apply { writeText("stub") }
            val epFile = File(dir, "valid-endpoint.json").apply {
                writeText(
                    """{"protocolVersion":1,"pipeName":"\\\\.\\pipe\\test_pipe","exePath":${RelayPipeClient.jsonQuote(fakeExe.absolutePath)},"pid":99}"""
                )
            }
            val reqJson = RelayPipeClient.buildIngestTextJson(text = "hello", title = "hello.txt")

            var launched = false
            var postPingIngestCalls = 0
            val res = RelayPipeClient.pushWithAutoStart(
                requestJson = reqJson,
                endpointFile = epFile,
                launchWaitMs = 1500L,
                pollIntervalMs = 20L,
                transport = { _, body ->
                    if (!launched) throw IOException("pipe not listening")
                    if (body.contains(""""method":"ping"""")) {
                        IngestPipeResponse(ok = true)
                    } else {
                        postPingIngestCalls++
                        throw IOException("Empty response from ClipRelay pipe")
                    }
                },
                spawnApp = { launched = true }
            )

            assertFalse(res.ok)
            assertTrue(res.autoLaunched)
            assertEquals(RelayPipeErrorCode.TRANSPORT_ERROR, res.errorCode)
            assertEquals("Empty response from ClipRelay pipe", res.errorDetail)
            assertEquals(1, postPingIngestCalls, "real request must not be retried inside ping polling loop")
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun initialTimeoutDoesNotTriggerAutoLaunch() {
        val dir = Files.createTempDirectory("cliprelay-jb-timeout-nospawn").toFile()
        try {
            val fakeExe = File(dir, "clip-relay-bin").apply { writeText("stub") }
            val epFile = File(dir, "valid-endpoint.json").apply {
                writeText(
                    """{"protocolVersion":1,"pipeName":"\\\\.\\pipe\\test_pipe","exePath":${RelayPipeClient.jsonQuote(fakeExe.absolutePath)},"pid":99}"""
                )
            }
            val reqJson = RelayPipeClient.buildIngestTextJson(text = "hello", title = "hello.txt")

            var spawned = false
            val res = RelayPipeClient.pushWithAutoStart(
                requestJson = reqJson,
                endpointFile = epFile,
                transport = { _, _ -> throw SocketTimeoutException("ClipRelay pipe request timed out after 30000ms") },
                spawnApp = { spawned = true }
            )

            assertFalse(spawned, "timeout on an existing pipe must not spawn a duplicate app instance")
            assertFalse(res.ok)
            assertFalse(res.autoLaunched)
            assertEquals(RelayPipeErrorCode.TRANSPORT_ERROR, res.errorCode)
            assertTrue(res.errorDetail?.contains("timed out") == true)
        } finally {
            dir.deleteRecursively()
        }
    }
}
