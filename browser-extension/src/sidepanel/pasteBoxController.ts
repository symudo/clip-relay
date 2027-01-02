import { probeArchiveEnvelope } from '../../../protocol/ts/archiveEnvelope'
import { estimateBlockClipForChat } from '../../../protocol/ts/blockclipParser'
import { formatBytes, makeTextFileName, utf8ByteLength } from '../../../protocol/ts/fileNaming'
import { splitPlainTextAttachment } from '../shared/archiveRestore'
import type { RecoveryAttachment } from '../shared/recovery'
import type { ExtensionSettings } from '../shared/settings'
import { $, needsFocusHandoff, setStatus, triggerDownload } from './dom'
import { focusFirstVisible, restoreFocusIfContained } from './focusHandoff'
import { createPlainTextWorkbenchItem, PlainTextController } from './plainTextController'
import type { WorkbenchItem, WorkbenchStore } from './workbenchStore'

export interface PasteBoxControllerDeps {
  isDemoMode: boolean
  store: WorkbenchStore
  getSettings: () => ExtensionSettings
  getMaxAttachmentBytes: () => number
  mergeIntoWorkbench: (incoming: WorkbenchItem[]) => number
  importArchiveEnvelope: (rawText: string) => Promise<'stored' | 'injected' | 'partial' | 'error'>
  importBlockClipText: (rawText: string) => number
  injectAttachmentsIntoActiveTab: (
    attachments: RecoveryAttachment[],
    summary: string,
    sourceLabel?: string
  ) => Promise<boolean>
}

export interface PasteBoxController {
  setManualPasteExpanded: (expanded: boolean, focusInput?: boolean) => void
  setPasteInputValue: (value: string) => void
  renderPlainTextSecretBanner: (text: string) => void
  updatePlainTextControls: (options?: { immediateScan?: boolean }) => void
  tryParsePasteBox: () => Promise<void>
  handlePlainTextAction: (downloadOnly: boolean) => Promise<void>
  addPlainTextAsSingleWorkbenchFile: (rawText: string) => void
  bindEvents: () => void
}

interface PasteBoxControllerContext {
  deps: PasteBoxControllerDeps
  plainTextController: PlainTextController
  plainTextSecretScanTimer: ReturnType<typeof setTimeout> | null
}

const PLAIN_TEXT_SECRET_SCAN_DEBOUNCE_MS = 200

function setManualPasteExpanded(expanded: boolean, focusInput = false): void {
  const wrap = $('bc-paste-wrap')
  const toggleBtn = $('btn-toggle-manual-paste')
  wrap.classList.toggle('hidden', !expanded)
  toggleBtn.setAttribute('aria-expanded', expanded ? 'true' : 'false')
  if (expanded && focusInput) {
    $<HTMLTextAreaElement>('bc-paste-input').focus()
  }
}

function setPasteInputValue(ctx: PasteBoxControllerContext, value: string): void {
  ctx.plainTextController.setValue(value)
  $<HTMLTextAreaElement>('bc-paste-input').value = value
}

function renderPlainTextSecretBanner(ctx: PasteBoxControllerContext, text: string): void {
  const secretBanner = document.getElementById('plain-text-secret-banner')
  if (!secretBanner) return
  const redactBtn = document.getElementById('btn-redact-plain-text')
  const undoBtn = document.getElementById('btn-undo-redact-plain-text')
  const secretText = document.getElementById('plain-text-secret-text')
  const state = ctx.plainTextController.getSecretBannerState(text)
  if (state.visible) {
    if (secretText) {
      secretText.textContent = state.message
    }
    redactBtn?.classList.toggle('hidden', !state.showRedactButton)
    undoBtn?.classList.toggle('hidden', !state.showUndoButton)
    secretBanner.classList.remove('hidden')
  } else {
    restoreFocusIfContained(secretBanner, [document.getElementById('bc-paste-input')])
    secretBanner.classList.add('hidden')
  }
}

function updatePlainTextControls(ctx: PasteBoxControllerContext, options: { immediateScan?: boolean } = {}): void {
  const pasteInput = $<HTMLTextAreaElement>('bc-paste-input')
  const text = pasteInput.value
  const controls = $('plain-text-controls')
  const secretBanner = document.getElementById('plain-text-secret-banner')
  if (ctx.plainTextSecretScanTimer !== null) {
    clearTimeout(ctx.plainTextSecretScanTimer)
    ctx.plainTextSecretScanTimer = null
  }
  if (!text.trim() || probeArchiveEnvelope(text).match || estimateBlockClipForChat(text, 1).match) {
    controls.classList.add('hidden')
    secretBanner?.classList.add('hidden')
    return
  }
  const bytes = utf8ByteLength(text)
  const lines = text.split('\n').length
  $('text-stats').textContent = `${text.length.toLocaleString()} 字符 · ${lines} 行 · ${formatBytes(bytes)}`
  controls.classList.remove('hidden')
  if (secretBanner) {
    if (options.immediateScan !== false) {
      renderPlainTextSecretBanner(ctx, text)
    } else {
      ctx.plainTextSecretScanTimer = setTimeout(() => {
        ctx.plainTextSecretScanTimer = null
        const current = $<HTMLTextAreaElement>('bc-paste-input').value
        if (!current.trim() || probeArchiveEnvelope(current).match || estimateBlockClipForChat(current, 1).match) {
          secretBanner.classList.add('hidden')
          return
        }
        renderPlainTextSecretBanner(ctx, current)
      }, PLAIN_TEXT_SECRET_SCAN_DEBOUNCE_MS)
    }
  }
}

async function tryParsePasteBox(ctx: PasteBoxControllerContext): Promise<void> {
  const pasteInput = $<HTMLTextAreaElement>('bc-paste-input')
  const raw = pasteInput.value
  if (!raw.trim()) {
    $('plain-text-controls').classList.add('hidden')
    return
  }
  try {
    if (probeArchiveEnvelope(raw).match) {
      const outcome = await ctx.deps.importArchiveEnvelope(raw)
      if (outcome !== 'error') {
        setPasteInputValue(ctx, '')
        $('plain-text-controls').classList.add('hidden')
      }
      return
    }
    const count = ctx.deps.importBlockClipText(raw)
    if (count > 0) {
      setPasteInputValue(ctx, '')
      $('plain-text-controls').classList.add('hidden')
    } else {
      updatePlainTextControls(ctx)
      setStatus('已识别为纯文本，可设置文件名与后缀后直接注入、导出或加入列表')
    }
  } catch (err) {
    setStatus(`❌ 解析失败：${err instanceof Error ? err.message : String(err)}`)
  }
}

async function handlePlainTextAction(ctx: PasteBoxControllerContext, downloadOnly: boolean): Promise<void> {
  const text = $<HTMLTextAreaElement>('bc-paste-input').value
  if (!text.trim()) {
    setStatus('请先粘贴文本内容')
    return
  }
  const settings = ctx.deps.getSettings()
  const customName = $<HTMLInputElement>('text-custom-name').value.trim()
  const ext = $<HTMLSelectElement>('text-ext-select').value || settings.defaultTextExt
  const { fileName } = makeTextFileName(text, customName, ext, settings.smartFileName)
  const attachments = splitPlainTextAttachment(text, fileName, ctx.deps.getMaxAttachmentBytes())
  const totalBytes = attachments.reduce((sum, a) => sum + a.bytes.byteLength, 0)

  if (downloadOnly) {
    for (const att of attachments) {
      triggerDownload(att.bytes, att.fileName, att.mimeType)
    }
    setStatus(
      attachments.length > 1
        ? `✅ 已按 ≤${settings.maxAttachmentSizeMb} MB 拆分导出 ${attachments.length} 个文件 (${formatBytes(totalBytes)})`
        : `✅ 已导出 ${fileName} (${formatBytes(totalBytes)})`
    )
    return
  }
  if (ctx.deps.isDemoMode) {
    setStatus(
      attachments.length > 1
        ? `演示模式：已按 ≤${settings.maxAttachmentSizeMb} MB 拆分为 ${attachments.length} 个附件`
        : `演示模式：已将 ${text.length} 字转为 ${fileName}`
    )
    return
  }

  const summary =
    attachments.length > 1
      ? `${fileName}（按 ≤${settings.maxAttachmentSizeMb} MB 拆分为 ${attachments.length} 份）`
      : fileName
  await ctx.deps.injectAttachmentsIntoActiveTab(attachments, summary, 'Text')
}

function addPlainTextAsSingleWorkbenchFile(ctx: PasteBoxControllerContext, rawText: string): void {
  if (!rawText.trim()) return
  const settings = ctx.deps.getSettings()
  const customName = $<HTMLInputElement>('text-custom-name').value.trim()
  const ext = $<HTMLSelectElement>('text-ext-select').value || settings.defaultTextExt
  const entry = createPlainTextWorkbenchItem({
    id: ctx.deps.store.nextId('raw'),
    rawText,
    customName,
    defaultExt: ext,
    smartFileName: settings.smartFileName
  })
  ctx.deps.store.setLastArchiveSource(null)
  ctx.deps.mergeIntoWorkbench([entry])
  setPasteInputValue(ctx, '')
  $('plain-text-controls').classList.add('hidden')
  setStatus(`✅ 已作为单文件 ${entry.relativePath} 加入列表（当前共 ${ctx.deps.store.getItems().length} 个）`)
}

function bindPasteBoxEvents(ctx: PasteBoxControllerContext): void {
  $('btn-toggle-manual-paste').addEventListener('click', () => {
    const isHidden = $('bc-paste-wrap').classList.contains('hidden')
    setManualPasteExpanded(isHidden, isHidden)
  })

  const pasteInput = $<HTMLTextAreaElement>('bc-paste-input')
  pasteInput.addEventListener('paste', () => {
    setTimeout(() => void tryParsePasteBox(ctx), 30)
  })
  pasteInput.addEventListener('input', () => {
    ctx.plainTextController.setValue(pasteInput.value)
    updatePlainTextControls(ctx, { immediateScan: false })
  })
  $('btn-parse-bc').addEventListener('click', () => {
    if (!pasteInput.value.trim()) {
      pasteInput.focus()
      setStatus('请先粘贴 ClipRelay 归档、代码片段或纯文本')
      return
    }
    void tryParsePasteBox(ctx)
  })
  $('btn-clear-paste').addEventListener('click', () => {
    setPasteInputValue(ctx, '')
    $('plain-text-controls').classList.add('hidden')
  })
  $('btn-add-raw-as-file').addEventListener('click', () => addPlainTextAsSingleWorkbenchFile(ctx, pasteInput.value))
  const redactPlainTextBtn = $('btn-redact-plain-text')
  redactPlainTextBtn.addEventListener('click', () => {
    const res = ctx.plainTextController.redact(pasteInput.value)
    if (!res.changed) return
    const shouldRestoreFocus = document.activeElement === redactPlainTextBtn
    pasteInput.value = res.value
    updatePlainTextControls(ctx)
    setStatus(`✅ 已脱敏 ${res.matchCount} 处密钥（仅修改发送副本，可随时撤销）`)
    if (shouldRestoreFocus && needsFocusHandoff(redactPlainTextBtn)) {
      focusFirstVisible([
        document.getElementById('btn-undo-redact-plain-text'),
        document.getElementById('btn-redact-plain-text'),
        pasteInput
      ])
    }
  })
  const undoRedactPlainTextBtn = $('btn-undo-redact-plain-text')
  undoRedactPlainTextBtn.addEventListener('click', () => {
    const res = ctx.plainTextController.undo()
    if (!res.restored) return
    const shouldRestoreFocus = document.activeElement === undoRedactPlainTextBtn
    pasteInput.value = res.value
    updatePlainTextControls(ctx)
    setStatus('已撤销纯文本脱敏，恢复原始内容')
    if (shouldRestoreFocus && needsFocusHandoff(undoRedactPlainTextBtn)) {
      focusFirstVisible([document.getElementById('btn-redact-plain-text'), pasteInput])
    }
  })
  $('btn-inject-text').addEventListener('click', () => void handlePlainTextAction(ctx, false))
  $('btn-download-text').addEventListener('click', () => void handlePlainTextAction(ctx, true))
}

export function createPasteBoxController(deps: PasteBoxControllerDeps): PasteBoxController {
  const ctx: PasteBoxControllerContext = {
    deps,
    plainTextController: new PlainTextController(),
    plainTextSecretScanTimer: null
  }

  return {
    setManualPasteExpanded,
    setPasteInputValue: (value: string) => setPasteInputValue(ctx, value),
    renderPlainTextSecretBanner: (text: string) => renderPlainTextSecretBanner(ctx, text),
    updatePlainTextControls: (options?: { immediateScan?: boolean }) => updatePlainTextControls(ctx, options),
    tryParsePasteBox: () => tryParsePasteBox(ctx),
    handlePlainTextAction: (downloadOnly: boolean) => handlePlainTextAction(ctx, downloadOnly),
    addPlainTextAsSingleWorkbenchFile: (rawText: string) => addPlainTextAsSingleWorkbenchFile(ctx, rawText),
    bindEvents: () => bindPasteBoxEvents(ctx)
  }
}
