package com.symudo.blockclip

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import java.io.File
import java.io.IOException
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
        } finally {
            dir.deleteRecursively()
        }
    }
}
