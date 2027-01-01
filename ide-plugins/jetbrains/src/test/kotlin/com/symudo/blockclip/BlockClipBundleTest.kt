package com.symudo.blockclip

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import java.io.File
import java.io.InputStreamReader
import java.nio.charset.StandardCharsets
import java.text.MessageFormat
import java.util.Properties

class BlockClipBundleTest {

    private val cjkRegex = Regex("[\\u3400-\\u9fff\\uf900-\\ufaff]")

    private fun loadProperties(resourcePath: String): Properties {
        val stream = javaClass.classLoader.getResourceAsStream(resourcePath)
        assertNotNull(stream, "Missing resource bundle: $resourcePath")
        return Properties().apply {
            InputStreamReader(stream!!, StandardCharsets.UTF_8).use { load(it) }
        }
    }

    private fun formatFromBundle(bundle: Properties, bundleName: String, key: String, params: Array<out Any>): String {
        val template = bundle.getProperty(key)
        assertNotNull(template, "Missing key '$key' in $bundleName")
        assertTrue(template!!.isNotBlank(), "Blank value for key '$key' in $bundleName")
        return if (params.isEmpty()) template else MessageFormat.format(template, *params)
    }

    @Test
    fun englishAndChineseBundlesHaveExactKeyParityAndPlatformNeutralCopy() {
        val en = loadProperties("messages/BlockClipBundle.properties")
        val zh = loadProperties("messages/BlockClipBundle_zh_CN.properties")

        val enKeys = en.stringPropertyNames().sorted()
        val zhKeys = zh.stringPropertyNames().sorted()
        assertEquals(enKeys, zhKeys, "English and Simplified Chinese bundles must have identical keys")

        for (key in enKeys) {
            val enVal = en.getProperty(key)
            val zhVal = zh.getProperty(key)
            assertTrue(enVal.isNotBlank(), "English value for '$key' must not be blank")
            assertTrue(zhVal.isNotBlank(), "Chinese value for '$key' must not be blank")
            assertFalse(cjkRegex.containsMatchIn(enVal), "English value for '$key' must not contain CJK characters: $enVal")
            assertFalse(enVal.lowercase().contains("clip-relay.exe"), "English value for '$key' must not mention clip-relay.exe")
            assertFalse(zhVal.lowercase().contains("clip-relay.exe"), "Chinese value for '$key' must not mention clip-relay.exe")
        }

        assertEquals("JetBrains Clip Stack", en.getProperty("relay.source.stack"))
        assertEquals("JetBrains 暂存栈", zh.getProperty("relay.source.stack"))
    }

    @Test
    fun everyRelayPipeErrorCodeResolvesInEnglishAndSimplifiedChinese() {
        val en = loadProperties("messages/BlockClipBundle.properties")
        val zh = loadProperties("messages/BlockClipBundle_zh_CN.properties")
        val detailCodes = setOf(
            RelayPipeErrorCode.SPAWN_FAILED,
            RelayPipeErrorCode.INGEST_FAILED,
            RelayPipeErrorCode.TRANSPORT_ERROR
        )

        for (code in RelayPipeErrorCode.entries) {
            val enMsg = RelayPipeErrorFormatter.formatError(code, null) { k, p ->
                formatFromBundle(en, "BlockClipBundle.properties", k, p)
            }
            val zhMsg = RelayPipeErrorFormatter.formatError(code, null) { k, p ->
                formatFromBundle(zh, "BlockClipBundle_zh_CN.properties", k, p)
            }
            assertTrue(enMsg.isNotBlank(), "English message for $code must not be blank")
            assertTrue(zhMsg.isNotBlank(), "Chinese message for $code must not be blank")
            assertFalse(cjkRegex.containsMatchIn(enMsg), "English message for $code must not contain CJK: $enMsg")
            assertFalse(enMsg.lowercase().contains("clip-relay.exe"))
            assertFalse(zhMsg.lowercase().contains("clip-relay.exe"))

            val enDetailMsg = RelayPipeErrorFormatter.formatError(code, "raw-detail-99") { k, p ->
                formatFromBundle(en, "BlockClipBundle.properties", k, p)
            }
            val zhDetailMsg = RelayPipeErrorFormatter.formatError(code, "raw-detail-99") { k, p ->
                formatFromBundle(zh, "BlockClipBundle_zh_CN.properties", k, p)
            }
            if (code in detailCodes) {
                assertTrue(enDetailMsg.contains("raw-detail-99"), "English $code must preserve errorDetail")
                assertTrue(zhDetailMsg.contains("raw-detail-99"), "Chinese $code must preserve errorDetail")
            }

            val enWrapped = formatFromBundle(en, "BlockClipBundle.properties", "notification.relay.error", arrayOf(enMsg))
            val zhWrapped = formatFromBundle(zh, "BlockClipBundle_zh_CN.properties", "notification.relay.error", arrayOf(zhMsg))
            assertFalse(cjkRegex.containsMatchIn(enWrapped), "Wrapped English notification for $code must not contain CJK")
            assertTrue(zhWrapped.isNotBlank())
        }

        val enUnknown = RelayPipeErrorFormatter.formatError(null, null) { k, p ->
            formatFromBundle(en, "BlockClipBundle.properties", k, p)
        }
        val zhUnknown = RelayPipeErrorFormatter.formatError(null, null) { k, p ->
            formatFromBundle(zh, "BlockClipBundle_zh_CN.properties", k, p)
        }
        assertTrue(enUnknown.isNotBlank())
        assertTrue(zhUnknown.isNotBlank())
        assertFalse(cjkRegex.containsMatchIn(enUnknown))
    }

    @Test
    fun allKotlinBundleMessageKeysExistInBothBundlesAndFallbacksAvoidStaleEvent() {
        val en = loadProperties("messages/BlockClipBundle.properties")
        val zh = loadProperties("messages/BlockClipBundle_zh_CN.properties")

        val srcDir = listOf(
            File("src/main/kotlin"),
            File("ide-plugins/jetbrains/src/main/kotlin")
        ).firstOrNull { it.isDirectory }
        assertNotNull(srcDir, "Expected JetBrains Kotlin source directory to exist")

        val ktFiles = srcDir!!.walkTopDown().filter { it.isFile && it.extension == "kt" }.toList()
        assertTrue(ktFiles.isNotEmpty(), "Expected at least one Kotlin source file")

        val keyRegex = Regex("""BlockClipBundle\.message\(\s*"([^"]+)"""")
        val missingEn = mutableListOf<String>()
        val missingZh = mutableListOf<String>()

        for (file in ktFiles) {
            val content = file.readText(StandardCharsets.UTF_8)
            for (match in keyRegex.findAll(content)) {
                val key = match.groupValues[1]
                if (en.getProperty(key) == null) missingEn.add("${file.name}:$key")
                if (zh.getProperty(key) == null) missingZh.add("${file.name}:$key")
            }
        }
        assertEquals(emptyList<String>(), missingEn, "Missing keys in BlockClipBundle.properties")
        assertEquals(emptyList<String>(), missingZh, "Missing keys in BlockClipBundle_zh_CN.properties")

        val sendToRelaySrc = ktFiles.first { it.name == "SendToRelayAction.kt" }.readText(StandardCharsets.UTF_8)
        val sendStackSrc = ktFiles.first { it.name == "SendStackToRelayAction.kt" }.readText(StandardCharsets.UTF_8)
        assertFalse(sendToRelaySrc.contains(".actionPerformed(e)"), "SendToRelayAction must not reuse stale AnActionEvent in async notification callback")
        assertFalse(sendStackSrc.contains(".actionPerformed(e)"), "SendStackToRelayAction must not reuse stale AnActionEvent in async notification callback")
        assertTrue(sendStackSrc.contains("BlockClipSettings.getCurrentMaxSizeMB()"), "SendStackToRelayAction must enforce maxSizeMB")
    }
}
