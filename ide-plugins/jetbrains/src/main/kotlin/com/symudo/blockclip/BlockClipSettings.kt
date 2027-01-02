package com.symudo.blockclip

import com.intellij.openapi.application.ApplicationManager
import com.intellij.openapi.components.PersistentStateComponent
import com.intellij.openapi.components.Service
import com.intellij.openapi.components.State
import com.intellij.openapi.components.Storage

@Service(Service.Level.APP)
@State(
    name = "com.symudo.blockclip.BlockClipSettings",
    storages = [Storage("BlockClipSettings.xml")]
)
class BlockClipSettings : PersistentStateComponent<BlockClipSettings.StateData> {

    data class StateData(
        var maxContentSizeMB: Int = DEFAULT_MAX_CONTENT_SIZE_MB,
        var outputFormat: String = DEFAULT_OUTPUT_FORMAT,
        var promptTemplate: String = ""
    )

    private var state = StateData()

    override fun getState(): StateData = state

    override fun loadState(state: StateData) {
        this.state = StateData(
            maxContentSizeMB = state.maxContentSizeMB.coerceAtLeast(0),
            outputFormat = normalizeOutputFormat(state.outputFormat),
            promptTemplate = state.promptTemplate
        )
    }

    var maxContentSizeMB: Int
        get() = state.maxContentSizeMB
        set(value) {
            state.maxContentSizeMB = value.coerceAtLeast(0)
        }

    var outputFormat: String
        get() = normalizeOutputFormat(state.outputFormat)
        set(value) {
            state.outputFormat = normalizeOutputFormat(value)
        }

    var promptTemplate: String
        get() = state.promptTemplate
        set(value) {
            state.promptTemplate = value
        }

    companion object {
        const val DEFAULT_MAX_CONTENT_SIZE_MB = 50
        const val OUTPUT_FORMAT_MARKDOWN = "markdown"
        const val OUTPUT_FORMAT_XML = "xml"
        const val DEFAULT_OUTPUT_FORMAT = OUTPUT_FORMAT_MARKDOWN

        fun normalizeOutputFormat(raw: String?): String {
            return if (raw.equals(OUTPUT_FORMAT_XML, ignoreCase = true)) {
                OUTPUT_FORMAT_XML
            } else {
                OUTPUT_FORMAT_MARKDOWN
            }
        }

        fun getInstance(): BlockClipSettings? {
            return ApplicationManager.getApplication()?.getService(BlockClipSettings::class.java)
        }

        fun getCurrentMaxSizeMB(): Int {
            return getInstance()?.maxContentSizeMB ?: DEFAULT_MAX_CONTENT_SIZE_MB
        }

        fun getCurrentMaxLength(): Long {
            return MarkdownFormatter.resolveMaxContentLength(getCurrentMaxSizeMB())
        }

        fun getCurrentOutputFormat(): String {
            return getInstance()?.outputFormat ?: DEFAULT_OUTPUT_FORMAT
        }

        fun getCurrentPromptTemplate(): String {
            return getInstance()?.promptTemplate ?: ""
        }
    }
}
