package com.symudo.blockclip

import com.intellij.openapi.options.Configurable
import com.intellij.openapi.ui.ComboBox
import com.intellij.ui.components.JBLabel
import com.intellij.ui.components.JBTextField
import com.intellij.util.ui.FormBuilder
import com.intellij.util.ui.JBUI
import com.intellij.util.ui.UIUtil
import javax.swing.JComponent
import javax.swing.JPanel
import javax.swing.JSpinner
import javax.swing.SpinnerNumberModel

class BlockClipConfigurable : Configurable {

    private var maxSizeSpinner: JSpinner? = null
    private var outputFormatCombo: ComboBox<String>? = null
    private var promptTemplateField: JBTextField? = null

    override fun getDisplayName(): String = BlockClipBundle.message("settings.display.name")

    override fun createComponent(): JComponent {
        val currentVal = BlockClipSettings.getCurrentMaxSizeMB().coerceAtLeast(0)
        val maxVal = maxOf(DEFAULT_SPINNER_MAX_MB, currentVal)
        val spinner = JSpinner(SpinnerNumberModel(currentVal, 0, maxVal, 10))
        maxSizeSpinner = spinner

        val hintLabel = JBLabel(BlockClipBundle.message("settings.maxSizeMB.hint")).apply {
            foreground = JBUI.CurrentTheme.ContextHelp.FOREGROUND
            font = UIUtil.getLabelFont(UIUtil.FontSize.SMALL)
        }

        val formatCombo = ComboBox(arrayOf(BlockClipSettings.OUTPUT_FORMAT_MARKDOWN, BlockClipSettings.OUTPUT_FORMAT_XML)).apply {
            selectedItem = BlockClipSettings.getCurrentOutputFormat()
        }
        outputFormatCombo = formatCombo

        val formatHintLabel = JBLabel(BlockClipBundle.message("settings.outputFormat.hint")).apply {
            foreground = JBUI.CurrentTheme.ContextHelp.FOREGROUND
            font = UIUtil.getLabelFont(UIUtil.FontSize.SMALL)
        }

        val templateField = JBTextField(BlockClipSettings.getCurrentPromptTemplate())
        promptTemplateField = templateField

        val templateHintLabel = JBLabel(BlockClipBundle.message("settings.promptTemplate.hint")).apply {
            foreground = JBUI.CurrentTheme.ContextHelp.FOREGROUND
            font = UIUtil.getLabelFont(UIUtil.FontSize.SMALL)
        }

        return FormBuilder.createFormBuilder()
            .addLabeledComponent(JBLabel(BlockClipBundle.message("settings.maxSizeMB.label")), spinner, 1, false)
            .addComponent(hintLabel, 4)
            .addLabeledComponent(JBLabel(BlockClipBundle.message("settings.outputFormat.label")), formatCombo, 8, false)
            .addComponent(formatHintLabel, 4)
            .addLabeledComponent(JBLabel(BlockClipBundle.message("settings.promptTemplate.label")), templateField, 8, false)
            .addComponent(templateHintLabel, 4)
            .addComponentFillVertically(JPanel(), 0)
            .panel
    }

    override fun isModified(): Boolean {
        val spinnerVal = (maxSizeSpinner?.value as? Number)?.toInt() ?: return false
        val formatVal = BlockClipSettings.normalizeOutputFormat(outputFormatCombo?.selectedItem as? String)
        val templateVal = promptTemplateField?.text ?: ""
        return spinnerVal != BlockClipSettings.getCurrentMaxSizeMB() ||
            formatVal != BlockClipSettings.getCurrentOutputFormat() ||
            templateVal != BlockClipSettings.getCurrentPromptTemplate()
    }

    override fun apply() {
        val spinnerVal = (maxSizeSpinner?.value as? Number)?.toInt() ?: BlockClipSettings.DEFAULT_MAX_CONTENT_SIZE_MB
        val formatVal = BlockClipSettings.normalizeOutputFormat(outputFormatCombo?.selectedItem as? String)
        val templateVal = promptTemplateField?.text ?: ""
        BlockClipSettings.getInstance()?.let { settings ->
            settings.maxContentSizeMB = spinnerVal.coerceAtLeast(0)
            settings.outputFormat = formatVal
            settings.promptTemplate = templateVal
        }
    }

    override fun reset() {
        val currentVal = BlockClipSettings.getCurrentMaxSizeMB().coerceAtLeast(0)
        val spinner = maxSizeSpinner
        if (spinner != null) {
            val model = spinner.model as? SpinnerNumberModel
            if (model != null) {
                val currentMax = (model.maximum as? Number)?.toInt() ?: DEFAULT_SPINNER_MAX_MB
                if (currentVal > currentMax) {
                    model.maximum = currentVal
                }
            }
            spinner.value = currentVal
        }
        outputFormatCombo?.selectedItem = BlockClipSettings.getCurrentOutputFormat()
        promptTemplateField?.text = BlockClipSettings.getCurrentPromptTemplate()
    }

    override fun disposeUIResources() {
        maxSizeSpinner = null
        outputFormatCombo = null
        promptTemplateField = null
    }

    companion object {
        private const val DEFAULT_SPINNER_MAX_MB = 10000
    }
}
