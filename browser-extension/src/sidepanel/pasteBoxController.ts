import { probeArchiveEnvelope } from '../../../protocol/ts/archiveEnvelope'
import { estimateBlockClipForChat } from '../../../protocol/ts/blockclipParser'
import { formatBytes, makeTextFileName, utf8ByteLength } from '../../../protocol/ts/fileNaming'
import { redactSecretsInText, scanTextForSecrets } from '../../../protocol/ts/secretScanner'
import { splitPlainTextAttachment } from '../shared/archiveRestore'
import type { RecoveryAttachment } from '../shared/recovery'
import type { ExtensionSettings } from '../shared/settings'
import { $, needsFocusHandoff, setStatus, triggerDownload } from './dom'
import { focusFirstVisible, restoreFocusIfContained } from './focusHandoff'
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

let plainTextSecretScanTimer: ReturnType<typeof setTimeout> | null = null
let plainTextBeforeRedaction: string | null = null
const PLAIN_TEXT_SECRET_SCAN_DEBOUNCE_MS = 200

export function setManualPasteExpanded(expanded: boolean, focusInput = false): void {
  const wrap = $('bc-paste-wrap')
  const toggleBtn = $('btn-toggle-manual-paste')
  wrap.classList.toggle('hidden', !expanded)
  toggleBtn.setAttribute('aria-expanded', expanded ? 'true' : 'false')
  if (expanded && focusInput) {
    $<HTMLTextAreaElement>('bc-paste-input').focus()
  }
}

export function setPasteInputValue(value: string): void {
  plainTextBeforeRedaction = null
  $<HTMLTextAreaElement>('bc-paste-input').value = value
}

export function renderPlainTextSecretBanner(text: string): void {
  const secretBanner = document.getElementById('plain-text-secret-banner')
  if (!secretBanner) return
  const redactBtn = document.getElementById('btn-redact-plain-text')
  const undoBtn = document.getElementById('btn-undo-redact-plain-text')
  const secretText = document.getElementById('plain-text-secret-text')
  const scan = scanTextForSecrets(text)
  if (scan.matchCount > 0) {
    if (secretText) {
      const rulesLabel = scan.rules.slice(0, 3).join(', ')
      secretText.textContent = `检测到 ${scan.matchCount} 处敏感密钥（${rulesLabel}）`
    }
    redactBtn?.classList.remove('hidden')
    undoBtn?.classList.toggle('hidden', plainTextBeforeRedaction === null)
    secretBanner.classList.remove('hidden')
  } else if (plainTextBeforeRedaction !== null) {
    if (secretText) {
      secretText.textContent = '已对发送副本一键脱敏（本地原件不受影响）'
    }
    redactBtn?.classList.add('hidden')
    undoBtn?.classList.remove('hidden')
    secretBanner.classList.remove('hidden')
  } else {
    restoreFocusIfContained(secretBanner, [document.getElementById('bc-paste-input')])
    secretBanner.classList.add('hidden')
  }
}

export function updatePlainTextControls(options: { immediateScan?: boolean } = {}): void {
  const pasteInput = $<HTMLTextAreaElement>('bc-paste-input')
  const text = pasteInput.value
  const controls = $('plain-text-controls')
  const secretBanner = document.getElementById('plain-text-secret-banner')
  if (plainTextSecretScanTimer !== null) {
    clearTimeout(plainTextSecretScanTimer)
    plainTextSecretScanTimer = null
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
      renderPlainTextSecretBanner(text)
    } else {
      plainTextSecretScanTimer = setTimeout(() => {
        plainTextSecretScanTimer = null
        const current = $<HTMLTextAreaElement>('bc-paste-input').value
        if (!current.trim() || probeArchiveEnvelope(current).match || estimateBlockClipForChat(current, 1).match) {
          secretBanner.classList.add('hidden')
          return
        }
        renderPlainTextSecretBanner(current)
      }, PLAIN_TEXT_SECRET_SCAN_DEBOUNCE_MS)
    }
  }
}

async function tryParsePasteBox(deps: PasteBoxControllerDeps): Promise<void> {
  const pasteInput = $<HTMLTextAreaElement>('bc-paste-input')
  const raw = pasteInput.value
  if (!raw.trim()) {
    $('plain-text-controls').classList.add('hidden')
    return
  }
  try {
    if (probeArchiveEnvelope(raw).match) {
      const outcome = await deps.importArchiveEnvelope(raw)
      if (outcome !== 'error') {
        setPasteInputValue('')
        $('plain-text-controls').classList.add('hidden')
      }
      return
    }
    const count = deps.importBlockClipText(raw)
    if (count > 0) {
      setPasteInputValue('')
      $('plain-text-controls').classList.add('hidden')
    } else {
      updatePlainTextControls()
      setStatus('已识别为纯文本，可设置文件名与后缀后直接注入、导出或加入列表')
    }
  } catch (err) {
    setStatus(`❌ 解析失败：${err instanceof Error ? err.message : String(err)}`)
  }
}

async function handlePlainTextAction(deps: PasteBoxControllerDeps, downloadOnly: boolean): Promise<void> {
  const text = $<HTMLTextAreaElement>('bc-paste-input').value
  if (!text.trim()) {
    setStatus('请先粘贴文本内容')
    return
  }
  const settings = deps.getSettings()
  const customName = $<HTMLInputElement>('text-custom-name').value.trim()
  const ext = $<HTMLSelectElement>('text-ext-select').value || settings.defaultTextExt
  const { fileName } = makeTextFileName(text, customName, ext, settings.smartFileName)
  const attachments = splitPlainTextAttachment(text, fileName, deps.getMaxAttachmentBytes())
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
  if (deps.isDemoMode) {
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
  await deps.injectAttachmentsIntoActiveTab(attachments, summary, 'Text')
}

function addPlainTextAsSingleWorkbenchFile(deps: PasteBoxControllerDeps, rawText: string): void {
  if (!rawText.trim()) return
  const settings = deps.getSettings()
  const customName = $<HTMLInputElement>('text-custom-name').value.trim()
  const ext = $<HTMLSelectElement>('text-ext-select').value || settings.defaultTextExt
  const entry = deps.store.createPlainTextWorkbenchItem(rawText, customName, ext, settings.smartFileName)
  deps.store.setLastArchiveSource(null)
  deps.mergeIntoWorkbench([entry])
  setPasteInputValue('')
  $('plain-text-controls').classList.add('hidden')
  setStatus(`✅ 已作为单文件 ${entry.relativePath} 加入列表（当前共 ${deps.store.getItems().length} 个）`)
}

function bindPasteBoxEvents(deps: PasteBoxControllerDeps): void {
  $('btn-toggle-manual-paste').addEventListener('click', () => {
    const isHidden = $('bc-paste-wrap').classList.contains('hidden')
    setManualPasteExpanded(isHidden, isHidden)
  })

  const pasteInput = $<HTMLTextAreaElement>('bc-paste-input')
  pasteInput.addEventListener('paste', () => {
    setTimeout(() => void tryParsePasteBox(deps), 30)
  })
  pasteInput.addEventListener('input', () => {
    plainTextBeforeRedaction = null
    updatePlainTextControls({ immediateScan: false })
  })
  $('btn-parse-bc').addEventListener('click', () => {
    if (!pasteInput.value.trim()) {
      pasteInput.focus()
      setStatus('请先粘贴 ClipRelay 归档、代码片段或纯文本')
      return
    }
    void tryParsePasteBox(deps)
  })
  $('btn-clear-paste').addEventListener('click', () => {
    pasteInput.value = ''
    plainTextBeforeRedaction = null
    $('plain-text-controls').classList.add('hidden')
  })
  $('btn-add-raw-as-file').addEventListener('click', () => addPlainTextAsSingleWorkbenchFile(deps, pasteInput.value))
  const redactPlainTextBtn = $('btn-redact-plain-text')
  redactPlainTextBtn.addEventListener('click', () => {
    const res = redactSecretsInText(pasteInput.value)
    if (res.matchCount === 0) return
    const shouldRestoreFocus = document.activeElement === redactPlainTextBtn
    if (plainTextBeforeRedaction === null) {
      plainTextBeforeRedaction = pasteInput.value
    }
    pasteInput.value = res.redactedText
    updatePlainTextControls()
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
    if (plainTextBeforeRedaction === null) return
    const shouldRestoreFocus = document.activeElement === undoRedactPlainTextBtn
    pasteInput.value = plainTextBeforeRedaction
    plainTextBeforeRedaction = null
    updatePlainTextControls()
    setStatus('已撤销纯文本脱敏，恢复原始内容')
    if (shouldRestoreFocus && needsFocusHandoff(undoRedactPlainTextBtn)) {
      focusFirstVisible([document.getElementById('btn-redact-plain-text'), pasteInput])
    }
  })
  $('btn-inject-text').addEventListener('click', () => void handlePlainTextAction(deps, false))
  $('btn-download-text').addEventListener('click', () => void handlePlainTextAction(deps, true))
}

export function createPasteBoxController(deps: PasteBoxControllerDeps): PasteBoxController {
  plainTextSecretScanTimer = null
  plainTextBeforeRedaction = null

  return {
    setManualPasteExpanded,
    setPasteInputValue,
    renderPlainTextSecretBanner,
    updatePlainTextControls,
    tryParsePasteBox: () => tryParsePasteBox(deps),
    handlePlainTextAction: (downloadOnly: boolean) => handlePlainTextAction(deps, downloadOnly),
    addPlainTextAsSingleWorkbenchFile: (rawText: string) => addPlainTextAsSingleWorkbenchFile(deps, rawText),
    bindEvents: () => bindPasteBoxEvents(deps)
  }
}
