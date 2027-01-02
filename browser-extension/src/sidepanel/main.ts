import {
  base64ToBytes,
  bytesToBase64,
  decodeSinglePartArchive,
  probeArchiveEnvelope
} from '../../../protocol/ts/archiveEnvelope'
import {
  estimateBlockClipForChat,
  isSensitivePath,
  mergeParsedFiles,
  normalizePath,
  parseBlockClipText
} from '../../../protocol/ts/blockclipParser'
import { formatBytes, makeTextFileName, utf8ByteLength } from '../../../protocol/ts/fileNaming'
import { buildDirectoryTreeText, buildSingleMarkdownText } from '../../../protocol/ts/markdownPacker'
import {
  getAllPromptTemplates,
  type PromptTemplate,
  resolvePromptTemplate,
  resolveTemplateInstruction
} from '../../../protocol/ts/promptTemplates'
import { redactSecretsInText, scanTextForSecrets } from '../../../protocol/ts/secretScanner'
import { estimateEntryTokens, estimateTokens, formatTokens } from '../../../protocol/ts/tokenEstimator'
import { buildSingleXmlText } from '../../../protocol/ts/xmlPacker'
import {
  type ExtractedZipFile,
  inferLanguageFromPath,
  inferMimeFromPath,
  readZipArchive
} from '../../../protocol/ts/zipReader'
import { buildRestoreAttachments, splitPlainTextAttachment } from '../shared/archiveRestore'
import { describeNativeBridgeError } from '../shared/bridgeCopy'
import { extApi, getCurrentWindowId, sendRuntimeMessage } from '../shared/browserApi'
import {
  type ActiveTabStatus,
  type ArchiveTransferIntent,
  type BgActiveTabInfoResponse,
  type BgNativeExportResponse,
  type BgNativeListResponse,
  type BgPendingArchiveResponse,
  type BgPushArchivePartResponse,
  type BgReadCompletedArchiveChunkResponse,
  DIRECT_IPC_MAX_RAW_BYTES,
  IPC_CHUNK_RAW_BYTES,
  type NativeBridgeStatus,
  type NativeDbItemSummary,
  type PendingArchiveSummary,
  type SidepanelEvent,
  shouldApplyActiveTabStatusEvent
} from '../shared/messages'
import {
  getDownloadActionLabel,
  type RecoveryAttachment,
  reconstructNativeExportRecoveryPayload,
  reconstructQuickInjectRecoveryPayload,
  SidepanelRecoveryState,
  type ZipPayloadResponseLike
} from '../shared/recovery'
import {
  DEFAULT_SETTINGS,
  type ExtensionSettings,
  loadSettings,
  type RestoreMode,
  SETTINGS_STORAGE_KEY,
  sanitizeSettings,
  saveSettings,
  type ThemeMode,
  type UploadMode
} from '../shared/settings'
import { WORKBENCH_CLEAR_UNDO_MS, type WorkbenchArchiveSource, WorkbenchClearUndoState } from '../shared/workbenchUndo'
import { focusFirstVisible, restoreFocusIfContained } from './focusHandoff'
import {
  formatLocalLibraryAnnouncement,
  formatLocalLibraryCountLabel,
  formatLocalLibraryRowActionLabels,
  LocalLibraryQueryController,
  type LocalLibraryRefreshTrigger,
  type LocalLibraryStateSnapshot,
  resolveLocalLibraryEmptyState
} from './localLibraryController'

const isDemoMode = new URLSearchParams(location.search).get('demo') === '1'

interface WorkbenchItemRedactionBackup {
  textContent: string
  bytes: Uint8Array
  estimatedTokens: number
  secretMatchCount: number
  secretRules: string[]
  isSensitive: boolean
  wasUnchecked: boolean
}

interface WorkbenchItem {
  id: string
  relativePath: string
  bytes: Uint8Array
  isBinary: boolean
  isMedia: boolean
  isSensitive: boolean
  mimeType: string
  language: string
  textContent?: string
  snippetCount: number
  estimatedTokens: number
  secretMatchCount?: number
  secretRules?: string[]
  originalBeforeRedaction?: WorkbenchItemRedactionBackup
}

const DEMO_ITEMS: WorkbenchItem[] = [
  {
    id: 'demo-1',
    relativePath: 'src/app/index.ts',
    bytes: new TextEncoder().encode('export function boot() {\n  console.log("ClipRelay ready")\n}\n'),
    isBinary: false,
    isMedia: false,
    isSensitive: false,
    mimeType: 'text/typescript',
    language: 'typescript',
    textContent: 'export function boot() {\n  console.log("ClipRelay ready")\n}\n',
    snippetCount: 1,
    estimatedTokens: estimateTokens('export function boot() {\n  console.log("ClipRelay ready")\n}\n')
  },
  {
    id: 'demo-2',
    relativePath: 'assets/ui-bug.png',
    bytes: new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13]),
    isBinary: true,
    isMedia: true,
    isSensitive: false,
    mimeType: 'image/png',
    language: 'png',
    snippetCount: 1,
    estimatedTokens: 0
  },
  {
    id: 'demo-3',
    relativePath: 'docs/architecture.pdf',
    bytes: new TextEncoder().encode('%PDF-1.7\n%%EOF\n'),
    isBinary: true,
    isMedia: true,
    isSensitive: false,
    mimeType: 'application/pdf',
    language: 'pdf',
    snippetCount: 1,
    estimatedTokens: 0
  },
  {
    id: 'demo-4',
    relativePath: '.env.local',
    bytes: new TextEncoder().encode('SECRET_KEY=demo\n'),
    isBinary: false,
    isMedia: false,
    isSensitive: true,
    mimeType: 'text/plain',
    language: 'dotenv',
    textContent: 'SECRET_KEY=demo\n',
    snippetCount: 1,
    estimatedTokens: estimateTokens('SECRET_KEY=demo\n')
  }
]

const $ = <T extends HTMLElement>(id: string): T => document.getElementById(id) as T

let settings: ExtensionSettings = { ...DEFAULT_SETTINGS }
let items: WorkbenchItem[] = []
const uncheckedIds = new Set<string>()
let itemSeq = 0
let lastArchiveSource: WorkbenchArchiveSource | null = null
let currentPendingArchive: PendingArchiveSummary | null = null
const recoveryState = new SidepanelRecoveryState()
const clearUndoState = new WorkbenchClearUndoState<WorkbenchItem>()
let injectingAttachments = false
let libItems: NativeDbItemSummary[] = []
let libConnected = false
let libExtensionId = ''
let libRefreshTimer: ReturnType<typeof setTimeout> | null = null
let libSearchTimer: ReturnType<typeof setTimeout> | null = null
let sidepanelWindowId: number | undefined
let siteStatusRevision = 0

function setStatus(text: string): void {
  $('status-bar').textContent = text
}

function clearRecoveryActions(): void {
  recoveryState.clear()
  document.getElementById('status-recovery-bar')?.classList.add('hidden')
}

let undoBarPointerHovered = false
let undoBarFocusWithin = false

function syncClearUndoPauseState(): void {
  if (!clearUndoState.get()) return
  if (undoBarPointerHovered || undoBarFocusWithin) {
    clearUndoState.pause()
  } else {
    clearUndoState.resume()
  }
}

function getClearUndoFocusFallbackCandidates(): (HTMLElement | null)[] {
  return [
    document.getElementById('btn-clear-workbench'),
    document.getElementById('btn-select-all'),
    document.querySelector<HTMLElement>('.tabs .tab.active')
  ]
}

function needsFocusHandoff(triggerEl: Element | null): boolean {
  const active = document.activeElement
  return active === null || active === document.body || active === triggerEl
}

function formatClearUndoMessage(clearedCount: number): string {
  const undoSeconds = Math.max(1, Math.round(WORKBENCH_CLEAR_UNDO_MS / 1000))
  return `已清空 ${clearedCount} 个文件（${undoSeconds} 秒内可撤销，悬停/聚焦暂停）`
}

function hideClearUndoBar(): void {
  undoBarPointerHovered = false
  undoBarFocusWithin = false
  clearUndoState.discard()
  const bar = document.getElementById('status-undo-bar')
  restoreFocusIfContained(bar, getClearUndoFocusFallbackCandidates())
  bar?.classList.add('hidden')
}

function showClearUndoBar(clearedCount: number): void {
  const bar = document.getElementById('status-undo-bar')
  bar?.classList.remove('hidden')
  const label = document.getElementById('status-undo-label')
  if (label) {
    const message = formatClearUndoMessage(clearedCount)
    label.textContent = ''
    label.textContent = message
  }
  undoBarPointerHovered = bar ? bar.matches(':hover') : false
  undoBarFocusWithin = bar !== null && document.activeElement instanceof Node && bar.contains(document.activeElement)
  syncClearUndoPauseState()
}

function clearWorkbenchList(): void {
  if (items.length === 0) return
  const clearBtn = document.getElementById('btn-clear-workbench')
  const fileListEl = document.getElementById('file-list')
  const activeEl = document.activeElement
  const shouldMoveFocusToUndo = activeEl !== null && (activeEl === clearBtn || Boolean(fileListEl?.contains(activeEl)))
  const snapshot = clearUndoState.capture(
    items,
    uncheckedIds,
    lastArchiveSource,
    () => {
      hideClearUndoBar()
    },
    WORKBENCH_CLEAR_UNDO_MS
  )
  items = []
  uncheckedIds.clear()
  lastArchiveSource = null
  renderFileList()
  showClearUndoBar(snapshot.clearedCount)
  setStatus(formatClearUndoMessage(snapshot.clearedCount))
  if (shouldMoveFocusToUndo) {
    focusFirstVisible([
      document.getElementById('btn-undo-clear'),
      document.getElementById('btn-select-all'),
      document.querySelector<HTMLElement>('.tabs .tab.active')
    ])
  }
}

function undoClearWorkbenchList(): void {
  undoBarPointerHovered = false
  undoBarFocusWithin = false
  const bar = document.getElementById('status-undo-bar')
  const shouldRestoreFocus =
    bar !== null &&
    document.activeElement !== null &&
    (bar === document.activeElement || bar.contains(document.activeElement))
  const snapshot = clearUndoState.take()
  bar?.classList.add('hidden')
  if (!snapshot) {
    if (shouldRestoreFocus) {
      focusFirstVisible(getClearUndoFocusFallbackCandidates())
    }
    return
  }
  items = [...snapshot.items]
  uncheckedIds.clear()
  for (const id of snapshot.uncheckedIds) {
    uncheckedIds.add(id)
  }
  lastArchiveSource = snapshot.lastArchiveSource
  renderFileList()
  setStatus(`已恢复 ${snapshot.items.length} 个文件`)
  if (shouldRestoreFocus) {
    focusFirstVisible(getClearUndoFocusFallbackCandidates())
  }
}

const DEFAULT_RECOVERY_LABEL = '注入失败，可重试或下载本地手动上传'

function showRecoveryActions(attachments: RecoveryAttachment[], summary: string, sourceLabel: string): void {
  recoveryState.set({ attachments, summary, sourceLabel })
  const downloadBtn = document.getElementById('btn-recovery-download')
  if (downloadBtn) {
    downloadBtn.textContent = getDownloadActionLabel(attachments)
  }
  const bar = document.getElementById('status-recovery-bar')
  bar?.classList.remove('hidden')
  const label = document.getElementById('status-recovery-label')
  if (label) {
    const message = label.textContent?.trim() || DEFAULT_RECOVERY_LABEL
    label.textContent = ''
    label.textContent = message
  }
}

function setManualPasteExpanded(expanded: boolean, focusInput = false): void {
  const wrap = $('bc-paste-wrap')
  const toggleBtn = $('btn-toggle-manual-paste')
  wrap.classList.toggle('hidden', !expanded)
  toggleBtn.setAttribute('aria-expanded', expanded ? 'true' : 'false')
  if (expanded && focusInput) {
    $<HTMLTextAreaElement>('bc-paste-input').focus()
  }
}

let plainTextSecretScanTimer: ReturnType<typeof setTimeout> | null = null
let plainTextBeforeRedaction: string | null = null
const PLAIN_TEXT_SECRET_SCAN_DEBOUNCE_MS = 200

function setPasteInputValue(value: string): void {
  plainTextBeforeRedaction = null
  $<HTMLTextAreaElement>('bc-paste-input').value = value
}

function renderPlainTextSecretBanner(text: string): void {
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

function updatePlainTextControls(options: { immediateScan?: boolean } = {}): void {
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

function triggerDownload(bytes: Uint8Array, fileName: string, mimeType: string): void {
  const buf = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
  const blob = new Blob([buf], { type: mimeType || 'application/octet-stream' })
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = fileName
  a.click()
  setTimeout(() => URL.revokeObjectURL(url), 30_000)
}

function updateMultipartBanner(pending: PendingArchiveSummary | null = currentPendingArchive): void {
  currentPendingArchive = pending
  const banner = $('multipart-banner')
  if (!pending) {
    banner.classList.add('hidden')
    return
  }
  banner.classList.remove('hidden')
  const missing: number[] = []
  for (let i = 1; i <= pending.total; i++) {
    if (!pending.receivedParts.includes(i)) missing.push(i)
  }
  const modeHint = pending.intent === 'quick_inject' ? '完成后自动注入对话' : '完成后载入工作台'
  $('multipart-title').textContent = `正在接收分片：${pending.name}`
  $('multipart-progress-text').textContent =
    `已接收 ${pending.receivedParts.length} / ${pending.total} 片（总计 ${formatBytes(pending.rawSize)} · 还差第 ${missing.join(', ')} 片 · ${modeHint}）`
  $('multipart-next-label').textContent =
    pending.intent === 'quick_inject' ? '读取剪贴板下一片并继续注入' : '读取剪贴板下一片'
}

async function syncPendingArchiveFromBackground(): Promise<void> {
  if (isDemoMode) {
    updateMultipartBanner(null)
    return
  }
  try {
    const res = await sendRuntimeMessage<BgPendingArchiveResponse>({ type: 'bg:getPendingArchive' })
    updateMultipartBanner(res?.ok ? (res.pending ?? null) : null)
  } catch {
    updateMultipartBanner(null)
  }
}

async function clearPendingArchiveInBackground(id?: string): Promise<void> {
  if (isDemoMode) {
    updateMultipartBanner(null)
    return
  }
  try {
    const res = await sendRuntimeMessage<BgPendingArchiveResponse>({ type: 'bg:clearPendingArchive', id })
    updateMultipartBanner(res?.ok ? (res.pending ?? null) : null)
  } catch {
    updateMultipartBanner(null)
  }
}

async function readWorkbenchZipFromBgResponse(res: ZipPayloadResponseLike): Promise<Uint8Array> {
  if (res.zipBase64) {
    return base64ToBytes(res.zipBase64)
  }
  if (!res.downloadToken || !res.totalChunks) {
    throw new Error('后台未返回归档数据')
  }
  const chunks: Uint8Array[] = []
  let totalLen = 0
  for (let chunkIndex = 0; chunkIndex < res.totalChunks; chunkIndex++) {
    const chunkRes = await sendRuntimeMessage<BgReadCompletedArchiveChunkResponse>({
      type: 'bg:readCompletedArchiveChunk',
      token: res.downloadToken,
      chunkIndex
    })
    if (!chunkRes?.ok || !chunkRes.dataBase64) {
      throw new Error(chunkRes?.error || `读取归档分片 ${chunkIndex + 1}/${res.totalChunks} 失败`)
    }
    const bytes = base64ToBytes(chunkRes.dataBase64)
    chunks.push(bytes)
    totalLen += bytes.byteLength
  }
  const merged = new Uint8Array(totalLen)
  let offset = 0
  for (const part of chunks) {
    merged.set(part, offset)
    offset += part.byteLength
  }
  return merged
}

async function loadZipBytesIntoWorkbench(zipBytes: Uint8Array, name: string): Promise<void> {
  const extracted = await readZipArchive(zipBytes)
  const incoming: WorkbenchItem[] = extracted.map((f) => ({
    id: `arc_${++itemSeq}`,
    relativePath: f.relativePath,
    bytes: f.bytes,
    isBinary: f.isBinary,
    isMedia: f.isMedia,
    isSensitive: f.isSensitive,
    mimeType: f.mimeType,
    language: f.language,
    textContent: f.textContent,
    snippetCount: 1,
    estimatedTokens: estimateEntryTokens(f.textContent, f.isBinary, f.isMedia),
    secretMatchCount: f.secretMatchCount ?? 0,
    secretRules: f.secretRules ?? []
  }))

  const wasEmpty = items.length === 0
  mergeIntoWorkbench(incoming)
  lastArchiveSource = wasEmpty ? { bytes: zipBytes, name, initialCount: incoming.length } : null

  $('plain-text-controls').classList.add('hidden')
  const mediaCount = incoming.filter((i) => i.isMedia).length
  setStatus(
    `✅ 已无损还原 ${name}：${incoming.length} 个文件${mediaCount > 0 ? `（含 ${mediaCount} 个图片/非文本）` : ''}`
  )
}

async function reportQuickInjectResult(res: BgPushArchivePartResponse): Promise<boolean> {
  const injectRes = res.injectResult
  if (injectRes?.ok) {
    clearRecoveryActions()
    const totalCount = injectRes.attachmentCount ?? injectRes.injectedCount ?? 1
    const okCount = injectRes.injectedCount ?? totalCount
    const partialNote = injectRes.failedCount && injectRes.failedCount > 0 ? `（失败 ${injectRes.failedCount} 个）` : ''
    const totalBytesText = typeof injectRes.totalBytes === 'number' ? ` · ${formatBytes(injectRes.totalBytes)}` : ''
    setStatus(
      `✅ 已注入 ${injectRes.summary || res.progress?.name || '归档'}（${okCount}/${totalCount} 个附件${partialNote}${totalBytesText} · ${injectRes.strategy || 'auto'}）`
    )
    return true
  }
  try {
    const recoveryPayload = await reconstructQuickInjectRecoveryPayload(res, settings, readWorkbenchZipFromBgResponse)
    if (recoveryPayload) {
      showRecoveryActions(recoveryPayload.attachments, recoveryPayload.summary, recoveryPayload.sourceLabel)
    } else {
      clearRecoveryActions()
    }
  } catch {
    clearRecoveryActions()
  }
  setStatus(`⚠️ 页面未接受注入：${injectRes?.error || '请刷新 AI 网页后重试'}`)
  return false
}

async function pushArchivePartToBackground(
  rawText: string,
  options: { intent?: ArchiveTransferIntent; restoreMode?: RestoreMode; customName?: string } = {}
): Promise<'stored' | 'injected' | 'partial' | 'error'> {
  if (isDemoMode) {
    const decoded = await decodeSinglePartArchive(rawText)
    await loadZipBytesIntoWorkbench(decoded.zipBytes, decoded.header.name)
    return 'stored'
  }

  const res = await sendRuntimeMessage<BgPushArchivePartResponse>({
    type: 'bg:pushArchivePart',
    rawText,
    intent: options.intent,
    restoreMode: options.restoreMode,
    customName: options.customName
  })

  updateMultipartBanner(res?.pending ?? null)

  if (!res?.ok) {
    setStatus(`❌ 归档解析失败：${res?.error || '未知错误'}`)
    return 'error'
  }

  if (!res.complete) {
    const p = res.progress
    if (p) {
      const nextHint = p.intent === 'quick_inject' ? '请复制下一片后点「继续注入」或直接 Ctrl+V' : '请继续复制下一片'
      setStatus(`📦 已接收分片 ${p.receivedParts.length}/${p.total} (${p.name})，${nextHint}`)
    }
    return 'partial'
  }

  if (res.intent === 'quick_inject') {
    const injected = await reportQuickInjectResult(res)
    return injected ? 'injected' : 'error'
  }

  const zipBytes = await readWorkbenchZipFromBgResponse(res)
  await loadZipBytesIntoWorkbench(zipBytes, res.progress?.name || 'archive.zip')
  return 'stored'
}

function mergeIntoWorkbench(incoming: WorkbenchItem[]): number {
  const byPath = new Map<string, number>()
  items.forEach((it, idx) => byPath.set(it.relativePath, idx))
  let added = 0
  let touched = 0

  for (const next of incoming) {
    const clean = normalizePath(next.relativePath)
    if (!clean) continue
    touched++
    let secretMatchCount = next.secretMatchCount
    let secretRules = next.secretRules
    if (secretMatchCount === undefined && !next.isBinary && next.textContent !== undefined) {
      const scan = scanTextForSecrets(next.textContent)
      secretMatchCount = scan.matchCount
      secretRules = scan.rules
    }
    const normalized: WorkbenchItem = {
      ...next,
      relativePath: clean,
      secretMatchCount: secretMatchCount ?? 0,
      secretRules: secretRules ?? [],
      isSensitive: isSensitivePath(clean) || (secretMatchCount ?? 0) > 0
    }
    const existingIdx = byPath.get(clean)
    if (existingIdx !== undefined) {
      uncheckedIds.delete(items[existingIdx].id)
      items[existingIdx] = normalized
    } else {
      byPath.set(clean, items.length)
      items.push(normalized)
      added++
    }
    if (normalized.isSensitive && settings.excludeSensitiveByDefault) {
      uncheckedIds.add(normalized.id)
    }
  }
  if (touched > 0) {
    hideClearUndoBar()
  }
  renderFileList()
  return added
}

async function importArchiveEnvelope(rawText: string): Promise<'stored' | 'injected' | 'partial' | 'error'> {
  return pushArchivePartToBackground(rawText, {
    intent: 'workbench_load',
    restoreMode: settings.restoreMode,
    customName: $<HTMLInputElement>('pack-custom-name').value.trim()
  })
}

function importBlockClipText(rawText: string): number {
  const parsed = parseBlockClipText(rawText)
  const merged = mergeParsedFiles(parsed)
  if (merged.length === 0) return 0

  const encoder = new TextEncoder()
  const incoming: WorkbenchItem[] = merged.map((m) => ({
    id: `bc_${++itemSeq}`,
    relativePath: m.relativePath,
    bytes: encoder.encode(m.content),
    isBinary: m.isBinary,
    isMedia: m.isBinary,
    isSensitive: m.isSensitive,
    mimeType: 'text/plain',
    language: m.language,
    textContent: m.content,
    snippetCount: m.snippetCount,
    estimatedTokens: estimateEntryTokens(m.content, m.isBinary, m.isBinary),
    secretMatchCount: m.secretMatchCount ?? 0,
    secretRules: m.secretRules ?? []
  }))
  lastArchiveSource = null
  mergeIntoWorkbench(incoming)
  $('plain-text-controls').classList.add('hidden')
  setStatus(`✅ 已解析 ${merged.length} 个代码文件（当前共 ${items.length} 个，可继续粘贴叠加）`)
  return merged.length
}

function createPlainTextWorkbenchItem(rawText: string, customName: string, ext: string): WorkbenchItem {
  const { fileName } = makeTextFileName(rawText, customName, ext, settings.smartFileName)
  const bytes = new TextEncoder().encode(rawText)
  const scan = scanTextForSecrets(rawText)
  return {
    id: `raw_${++itemSeq}`,
    relativePath: fileName,
    bytes,
    isBinary: false,
    isMedia: false,
    isSensitive: isSensitivePath(fileName) || scan.matchCount > 0,
    mimeType: inferMimeFromPath(fileName),
    language: inferLanguageFromPath(fileName),
    textContent: rawText,
    snippetCount: 1,
    estimatedTokens: estimateTokens(rawText),
    secretMatchCount: scan.matchCount,
    secretRules: scan.rules
  }
}

function addPlainTextAsSingleWorkbenchFile(rawText: string): void {
  if (!rawText.trim()) return
  const customName = $<HTMLInputElement>('text-custom-name').value.trim()
  const ext = $<HTMLSelectElement>('text-ext-select').value || settings.defaultTextExt
  const entry = createPlainTextWorkbenchItem(rawText, customName, ext)
  lastArchiveSource = null
  mergeIntoWorkbench([entry])
  setPasteInputValue('')
  $('plain-text-controls').classList.add('hidden')
  setStatus(`✅ 已作为单文件 ${entry.relativePath} 加入列表（当前共 ${items.length} 个）`)
}

const prefersDarkMedia =
  typeof window !== 'undefined' && typeof window.matchMedia === 'function'
    ? window.matchMedia('(prefers-color-scheme: dark)')
    : null

const prefersReducedMotionMedia =
  typeof window !== 'undefined' && typeof window.matchMedia === 'function'
    ? window.matchMedia('(prefers-reduced-motion: reduce)')
    : null

function resolveEffectiveTheme(mode: ThemeMode): 'light' | 'dark' {
  if (mode === 'light' || mode === 'dark') return mode
  return prefersDarkMedia?.matches ? 'dark' : 'light'
}

const THEME_CACHE_KEY = 'cliprelay_theme_cache_v1'

function applyThemeDom(mode: ThemeMode): void {
  const effective = resolveEffectiveTheme(mode)
  document.documentElement.setAttribute('data-theme', effective)
  try {
    localStorage.setItem(THEME_CACHE_KEY, mode)
  } catch {}
  const colorSchemeMeta = document.querySelector<HTMLMetaElement>('meta[name="color-scheme"]')
  if (colorSchemeMeta) {
    colorSchemeMeta.content = mode === 'system' ? 'light dark' : mode
  }
  const themeColorMeta = document.querySelector<HTMLMetaElement>('meta[name="theme-color"]')
  if (themeColorMeta) {
    themeColorMeta.content = effective === 'dark' ? '#1C1C1E' : '#F5F5F7'
  }
  const toggleBtn = document.getElementById('btn-theme-toggle')
  if (toggleBtn) {
    toggleBtn.setAttribute('aria-label', effective === 'dark' ? '切换为浅色外观' : '切换为深色外观')
    toggleBtn.title = effective === 'dark' ? '切换为浅色外观' : '切换为深色外观'
  }
  document.querySelectorAll<HTMLButtonElement>('#theme-segmented .seg-item').forEach((btn) => {
    const active = btn.dataset.themeChoice === mode
    btn.classList.toggle('active', active)
    btn.setAttribute('aria-pressed', active ? 'true' : 'false')
  })
}

// Synchronously hydrate cached theme before first async storage read to eliminate FOUC
try {
  const cached = localStorage.getItem(THEME_CACHE_KEY)
  if (cached === 'light' || cached === 'dark' || cached === 'system') {
    applyThemeDom(cached)
  } else {
    applyThemeDom('system')
  }
} catch {
  applyThemeDom('system')
}

interface ViewTransitionLike {
  ready: Promise<void>
  finished: Promise<void>
  skipTransition?: () => void
}

let themeFallbackTimer: ReturnType<typeof setTimeout> | null = null
let activeThemeTransition: ViewTransitionLike | null = null
let themeTransitionSeq = 0

function applyThemeWithTransition(mode: ThemeMode, originEl: HTMLElement | null = null): void {
  const prevEffective = document.documentElement.getAttribute('data-theme')
  const nextEffective = resolveEffectiveTheme(mode)
  const reducedMotion = Boolean(prefersReducedMotionMedia?.matches)

  if (!prevEffective || prevEffective === nextEffective || reducedMotion) {
    applyThemeDom(mode)
    return
  }

  const startVT = (
    document as unknown as {
      startViewTransition?: (cb: () => void) => ViewTransitionLike
    }
  ).startViewTransition

  if (typeof startVT !== 'function') {
    const root = document.documentElement
    root.classList.add('theme-transitioning')
    applyThemeDom(mode)
    if (themeFallbackTimer !== null) clearTimeout(themeFallbackTimer)
    themeFallbackTimer = setTimeout(() => {
      root.classList.remove('theme-transitioning')
      themeFallbackTimer = null
    }, 220)
    return
  }

  if (activeThemeTransition) {
    try {
      activeThemeTransition.skipTransition?.()
    } catch {}
    activeThemeTransition = null
  }

  const root = document.documentElement
  const seq = ++themeTransitionSeq
  const useReveal = Boolean(originEl)
  let cx = window.innerWidth / 2
  let cy = 0
  if (originEl) {
    const rect = originEl.getBoundingClientRect()
    cx = rect.left + rect.width / 2
    cy = rect.top + rect.height / 2
  }
  const endRadius = Math.hypot(Math.max(cx, window.innerWidth - cx), Math.max(cy, window.innerHeight - cy))

  root.classList.toggle('theme-reveal', useReveal)
  let vt: ViewTransitionLike
  try {
    vt = startVT.call(document, () => {
      applyThemeDom(mode)
    })
  } catch {
    root.classList.remove('theme-reveal')
    applyThemeDom(mode)
    return
  }

  activeThemeTransition = vt
  if (useReveal) {
    vt.ready
      .then(() => {
        if (seq !== themeTransitionSeq) return
        root.animate(
          {
            clipPath: [`circle(0px at ${cx}px ${cy}px)`, `circle(${endRadius}px at ${cx}px ${cy}px)`]
          },
          {
            duration: 340,
            easing: 'cubic-bezier(0.22, 1, 0.36, 1)',
            pseudoElement: '::view-transition-new(root)'
          }
        )
      })
      .catch(() => {})
  }
  vt.finished
    .catch(() => {})
    .finally(() => {
      if (seq === themeTransitionSeq) {
        root.classList.remove('theme-reveal')
        if (activeThemeTransition === vt) activeThemeTransition = null
      }
    })
}

function getMaxAttachmentBytes(): number {
  return settings.maxAttachmentSizeMb > 0 ? settings.maxAttachmentSizeMb * 1024 * 1024 : 0
}

function syncAttachmentLimitUi(): void {
  const input = document.getElementById('set-max-attachment-mb') as HTMLInputElement | null
  if (input && document.activeElement !== input) {
    input.value = String(settings.maxAttachmentSizeMb)
  }
  document.querySelectorAll<HTMLButtonElement>('#attachment-limit-presets .preset-pill').forEach((btn) => {
    const val = Number(btn.dataset.limitMb)
    const active = val === settings.maxAttachmentSizeMb
    btn.classList.toggle('active', active)
    btn.setAttribute('aria-pressed', active ? 'true' : 'false')
  })
}

function getActivePromptTemplate(): PromptTemplate | null {
  return resolvePromptTemplate(settings.activePromptTemplateId, settings.customPromptTemplates)
}

function getTemplateDisplayName(tpl: PromptTemplate): string {
  switch (tpl.id) {
    case 'none':
      return '提示词模板：无'
    case 'code_review':
      return '模板：Code Review（代码审查）'
    case 'bug_fix':
      return '模板：Bug Fix（缺陷排查）'
    case 'refactor':
      return '模板：Refactor（重构优化）'
    case 'explain':
      return '模板：Explain（代码讲解）'
    default:
      return `自定义：${tpl.name}`
  }
}

function syncPromptTemplateUi(): void {
  const select = document.getElementById('prompt-template-select') as HTMLSelectElement | null
  if (!select) return
  const allTemplates = getAllPromptTemplates(settings.customPromptTemplates)
  select.innerHTML = ''
  for (const tpl of allTemplates) {
    const opt = document.createElement('option')
    opt.value = tpl.id
    opt.textContent = getTemplateDisplayName(tpl)
    select.appendChild(opt)
  }
  select.value = settings.activePromptTemplateId

  const activeCustom = settings.customPromptTemplates.find((t) => t.id === settings.activePromptTemplateId)
  const deleteBtn = document.getElementById('btn-delete-custom-template')
  if (deleteBtn) {
    deleteBtn.classList.toggle('hidden', !activeCustom)
  }
}

function populateCustomTemplateEditor(tpl: PromptTemplate | null): void {
  const nameInput = document.getElementById('custom-template-name') as HTMLInputElement | null
  const bodyInput = document.getElementById('custom-template-body') as HTMLTextAreaElement | null
  const deleteBtn = document.getElementById('btn-delete-custom-template')
  if (!nameInput || !bodyInput) return
  if (tpl && !tpl.builtin) {
    nameInput.value = tpl.name
    bodyInput.value = tpl.template || tpl.instructions
    nameInput.dataset.editingId = tpl.id
    deleteBtn?.classList.remove('hidden')
  } else {
    nameInput.value = ''
    bodyInput.value = ''
    delete nameInput.dataset.editingId
    deleteBtn?.classList.add('hidden')
  }
}

function syncModeUi(animateTheme = false, themeOrigin: HTMLElement | null = null): void {
  document.querySelectorAll<HTMLButtonElement>('#mode-segmented .seg-item').forEach((btn) => {
    const active = btn.dataset.mode === settings.restoreMode
    btn.classList.toggle('active', active)
    btn.setAttribute('aria-pressed', active ? 'true' : 'false')
  })
  syncPromptTemplateUi()
  syncAttachmentLimitUi()
  if (animateTheme) {
    applyThemeWithTransition(settings.themeMode, themeOrigin)
  } else {
    applyThemeDom(settings.themeMode)
  }
  syncWorkbenchSummary()
}

function getChosenItems(): WorkbenchItem[] {
  return items.filter((i) => !uncheckedIds.has(i.id))
}

function createLucideTile(item: WorkbenchItem): HTMLSpanElement {
  const tile = document.createElement('span')
  let tint = 'tint-blue'
  let paths =
    '<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/>'
  if (item.isSensitive) {
    tint = 'tint-red'
    paths = '<rect width="18" height="11" x="3" y="11" rx="2" ry="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/>'
  } else if (item.mimeType.startsWith('image/')) {
    tint = 'tint-teal'
    paths =
      '<rect width="18" height="18" x="3" y="3" rx="2" ry="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/>'
  } else if (item.mimeType === 'application/pdf') {
    tint = 'tint-amber'
    paths =
      '<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M10 13H8"/><path d="M16 17H8"/>'
  } else if (item.isBinary) {
    tint = 'tint-indigo'
    paths =
      '<path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z"/><path d="m3.3 7 8.7 5 8.7-5"/><path d="M12 22V12"/>'
  }
  tile.className = `tile ${tint}`
  tile.setAttribute('aria-hidden', 'true')
  tile.innerHTML = `<svg class="ic" viewBox="0 0 24 24">${paths}</svg>`
  return tile
}

function syncWorkbenchSummary(): void {
  const checked = items.filter((i) => !uncheckedIds.has(i.id))
  const totalBytes = checked.reduce((sum, i) => sum + i.bytes.byteLength, 0)
  const totalTokens = checked.reduce((sum, i) => sum + i.estimatedTokens, 0)
  const hasAnyTokens = totalTokens > 0 || items.some((i) => i.estimatedTokens > 0)
  const mediaCount = checked.filter((i) => i.isMedia).length

  $('pack-count-label').textContent =
    `已选 ${checked.length} / ${items.length} 文件${mediaCount > 0 ? ` · 含 ${mediaCount} 媒体` : ''} · ${formatBytes(totalBytes)}${hasAnyTokens ? ` · ${formatTokens(totalTokens)}` : ''}`

  const clearBtn = document.getElementById('btn-clear-workbench') as HTMLButtonElement | null
  if (clearBtn) {
    clearBtn.disabled = items.length === 0
  }

  const sensitiveChecked = checked.filter((it) => it.isSensitive)
  const itemsWithSecrets = items.filter((it) => (it.secretMatchCount ?? 0) > 0)
  const redactedItems = items.filter((it) => it.originalBeforeRedaction !== undefined)
  const banner = $('sensitive-banner')
  const redactBtn = document.getElementById('btn-redact-sensitive')
  const undoRedactBtn = document.getElementById('btn-undo-redact-sensitive')
  const excludeBtn = document.getElementById('btn-exclude-sensitive')
  if (sensitiveChecked.length > 0 || itemsWithSecrets.length > 0 || redactedItems.length > 0) {
    banner.classList.remove('hidden')
    const ruleSet = new Set<string>()
    let totalSecretMatches = 0
    for (const it of itemsWithSecrets) {
      totalSecretMatches += it.secretMatchCount ?? 0
      for (const r of it.secretRules ?? []) ruleSet.add(r)
    }
    const rulesSummary = Array.from(ruleSet).slice(0, 3).join(', ')
    if (sensitiveChecked.length > 0 && totalSecretMatches > 0) {
      $('sensitive-text').textContent =
        `包含 ${sensitiveChecked.length} 个敏感文件（检测到 ${totalSecretMatches} 处密钥：${rulesSummary}）`
    } else if (sensitiveChecked.length > 0) {
      $('sensitive-text').textContent = `包含 ${sensitiveChecked.length} 个敏感文件（如 .env / 密钥）`
    } else if (totalSecretMatches > 0) {
      $('sensitive-text').textContent =
        `已拦截 ${itemsWithSecrets.length} 个含密钥文件（${totalSecretMatches} 处：${rulesSummary}），可一键脱敏后发送`
    } else {
      $('sensitive-text').textContent = `已对 ${redactedItems.length} 个含密钥文件开启出站脱敏（可随时撤销）`
    }
    redactBtn?.classList.toggle('hidden', totalSecretMatches === 0)
    undoRedactBtn?.classList.toggle('hidden', redactedItems.length === 0)
    excludeBtn?.classList.toggle('hidden', sensitiveChecked.length === 0)
  } else {
    restoreFocusIfContained(banner, [document.getElementById('btn-select-all')])
    banner.classList.add('hidden')
  }

  const limitHint = document.getElementById('size-limit-hint')
  if (limitHint) {
    const maxBytes = getMaxAttachmentBytes()
    if (maxBytes <= 0 || checked.length === 0) {
      limitHint.classList.add('hidden')
      limitHint.classList.remove('is-warn')
    } else {
      const oversizedUnsplittable = checked.filter(
        (it) => (it.isBinary || it.isMedia) && it.bytes.byteLength > maxBytes
      )
      if (oversizedUnsplittable.length > 0) {
        const names = oversizedUnsplittable
          .slice(0, 2)
          .map((it) => it.relativePath)
          .join('、')
        limitHint.textContent = `单文件超限（>${settings.maxAttachmentSizeMb} MB 且不可无损拆分）：${names}${oversizedUnsplittable.length > 2 ? ` 等 ${oversizedUnsplittable.length} 个` : ''}，请取消勾选或调大上限`
        limitHint.classList.add('is-warn')
        limitHint.classList.remove('hidden')
      } else if (totalBytes > maxBytes) {
        limitHint.textContent = `当前总计 ${formatBytes(totalBytes)}，超过单附件 ${settings.maxAttachmentSizeMb} MB 上限；注入或导出时将自动拆分为多个独立可读附件`
        limitHint.classList.remove('is-warn')
        limitHint.classList.remove('hidden')
      } else {
        limitHint.classList.add('hidden')
        limitHint.classList.remove('is-warn')
      }
    }
  }
}

function renderFileList(): void {
  const container = $('file-list')
  container.replaceChildren()
  syncWorkbenchSummary()

  if (items.length === 0) {
    const empty = document.createElement('div')
    empty.className = 'empty-state'
    empty.textContent =
      '工作台为空。点上方「读剪贴板一键注入」或「读入列表」，即可无损还原 ClipRelay 归档（含完整目录树、代码、图片与 PDF）。'
    container.appendChild(empty)
    return
  }

  for (const item of items) {
    const row = document.createElement('div')
    row.className = `file-row${item.isSensitive ? ' sensitive' : ''}`

    const mainLabel = document.createElement('label')
    mainLabel.className = 'file-row-main'

    const cb = document.createElement('input')
    cb.type = 'checkbox'
    cb.className = 'file-checkbox'
    cb.checked = !uncheckedIds.has(item.id)
    cb.addEventListener('change', () => {
      if (cb.checked) uncheckedIds.delete(item.id)
      else uncheckedIds.add(item.id)
      syncWorkbenchSummary()
    })

    const tile = createLucideTile(item)

    const meta = document.createElement('div')
    meta.className = 'file-meta'

    const pathEl = document.createElement('div')
    pathEl.className = 'file-path'
    pathEl.textContent = item.relativePath

    const sub = document.createElement('div')
    sub.className = 'file-sub'
    const addTag = (text: string, cls = '') => {
      const span = document.createElement('span')
      span.className = `tag ${cls}`.trim()
      span.textContent = text
      sub.appendChild(span)
    }

    addTag(item.isBinary ? item.mimeType : item.language)
    if (item.snippetCount > 1) addTag(`${item.snippetCount} 切片`)
    addTag(formatBytes(item.bytes.byteLength))
    if (item.estimatedTokens > 0) addTag(formatTokens(item.estimatedTokens))
    if (item.secretMatchCount && item.secretMatchCount > 0) {
      const ruleTag = (item.secretRules ?? []).slice(0, 2).join(', ')
      addTag(`密钥 ${item.secretMatchCount} (${ruleTag})`, 'sensitive-tag')
    } else if (item.isSensitive) {
      addTag('敏感', 'sensitive-tag')
    }

    meta.append(pathEl, sub)
    mainLabel.append(cb, tile, meta)

    const rmBtn = document.createElement('button')
    rmBtn.type = 'button'
    rmBtn.className = 'row-remove-btn'
    rmBtn.title = '从列表移除'
    rmBtn.setAttribute('aria-label', `移除 ${item.relativePath}`)
    rmBtn.innerHTML =
      '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>'
    rmBtn.addEventListener('click', (ev) => {
      ev.stopPropagation()
      const removedIndex = items.findIndex((x) => x.id === item.id)
      const shouldRestoreFocus = document.activeElement === rmBtn
      items = items.filter((x) => x.id !== item.id)
      uncheckedIds.delete(item.id)
      lastArchiveSource = null
      renderFileList()
      if (shouldRestoreFocus) {
        const remainingBtns = Array.from(container.querySelectorAll<HTMLButtonElement>('.row-remove-btn'))
        const targetIndex =
          remainingBtns.length > 0 ? Math.min(Math.max(removedIndex, 0), remainingBtns.length - 1) : -1
        focusFirstVisible([
          targetIndex >= 0 ? remainingBtns[targetIndex] : null,
          document.getElementById('btn-select-all')
        ])
      }
    })
    row.append(mainLabel, rmBtn)

    container.appendChild(row)
  }
}

async function injectAttachmentsIntoActiveTab(
  attachments: RecoveryAttachment[],
  summary: string,
  sourceLabel = 'ClipRelay'
): Promise<boolean> {
  if (injectingAttachments) {
    setStatus('正在注入上一批附件，请稍候…')
    return false
  }
  clearRecoveryActions()
  injectingAttachments = true
  const totalBytes = attachments.reduce((s, a) => s + a.bytes.byteLength, 0)
  if (isDemoMode) {
    injectingAttachments = false
    const names = attachments.map((a) => a.fileName).join(', ')
    setStatus(`演示模式：已生成 ${attachments.length} 个附件 [${names}] (${formatBytes(totalBytes)})`)
    return true
  }
  try {
    let injectRes: {
      ok: boolean
      injectedCount?: number
      failedCount?: number
      strategy?: string
      error?: string
    }

    if (totalBytes <= DIRECT_IPC_MAX_RAW_BYTES) {
      injectRes = await sendRuntimeMessage({
        type: 'bg:injectFiles',
        sourceLabel,
        files: attachments.map((a) => ({
          fileName: a.fileName,
          mimeType: a.mimeType,
          dataBase64: bytesToBase64(a.bytes)
        }))
      })
    } else {
      // Stream large payloads in <=12 MB raw (~16 MB Base64) chunks to stay far below Chrome's 64 MiB IPC ceiling
      const transferId = `tx_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`
      injectRes = { ok: false, error: '分片注入未完成' }
      for (let fileIndex = 0; fileIndex < attachments.length; fileIndex++) {
        const att = attachments[fileIndex]
        const totalChunks = Math.max(1, Math.ceil(att.bytes.byteLength / IPC_CHUNK_RAW_BYTES))
        for (let chunkIndex = 0; chunkIndex < totalChunks; chunkIndex++) {
          const start = chunkIndex * IPC_CHUNK_RAW_BYTES
          const slice = att.bytes.subarray(start, Math.min(att.bytes.byteLength, start + IPC_CHUNK_RAW_BYTES))
          injectRes = await sendRuntimeMessage({
            type: 'bg:injectFileChunk',
            transferId,
            fileIndex,
            fileCount: attachments.length,
            chunkIndex,
            totalChunks,
            fileName: att.fileName,
            mimeType: att.mimeType,
            dataBase64: bytesToBase64(slice),
            sourceLabel
          })
          if (!injectRes?.ok) break
        }
        if (!injectRes?.ok) break
      }
    }

    if (injectRes?.ok) {
      clearRecoveryActions()
      const okCount = injectRes.injectedCount ?? attachments.length
      const partialNote =
        injectRes.failedCount && injectRes.failedCount > 0 ? `（失败 ${injectRes.failedCount} 个）` : ''
      setStatus(
        `✅ 已注入 ${summary}（${okCount}/${attachments.length} 个附件${partialNote} · ${formatBytes(totalBytes)} · ${injectRes.strategy || 'auto'}）`
      )
      return true
    }
    showRecoveryActions(attachments, summary, sourceLabel)
    setStatus(`⚠️ 页面未接受注入：${injectRes?.error || '请刷新 AI 网页后重试'}`)
    return false
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err)
    showRecoveryActions(attachments, summary, sourceLabel)
    setStatus(`⚠️ 注入失败：${detail || '请先打开并刷新 AI 网页后重试'}`)
    return false
  } finally {
    injectingAttachments = false
  }
}

async function handleWorkbenchExport(downloadOnly: boolean): Promise<void> {
  const btn = $<HTMLButtonElement>('btn-inject-pack')
  btn.disabled = true
  try {
    const chosen = getChosenItems()
    if (chosen.length === 0) {
      setStatus('请先读入或粘贴并至少勾选 1 个文件')
      return
    }
    const customName = $<HTMLInputElement>('pack-custom-name').value.trim()
    const extracted: ExtractedZipFile[] = chosen.map((c) => ({
      relativePath: c.relativePath,
      bytes: c.bytes,
      isBinary: c.isBinary,
      isMedia: c.isMedia,
      isSensitive: c.isSensitive,
      mimeType: c.mimeType,
      language: c.language,
      textContent: c.textContent
    }))
    const canReuseRawZip =
      settings.restoreMode === 'zip' &&
      lastArchiveSource !== null &&
      chosen.length === lastArchiveSource.initialCount &&
      items.length === lastArchiveSource.initialCount

    const out = await buildRestoreAttachments(
      extracted,
      settings.restoreMode,
      customName,
      canReuseRawZip ? lastArchiveSource?.bytes : undefined,
      canReuseRawZip ? lastArchiveSource?.name : undefined,
      { maxAttachmentBytes: getMaxAttachmentBytes(), promptTemplate: getActivePromptTemplate() }
    )

    if (downloadOnly) {
      for (const att of out.attachments) {
        triggerDownload(att.bytes, att.fileName, att.mimeType)
      }
      setStatus(`✅ 已导出 ${out.attachments.length} 个文件 (${out.summary})`)
    } else {
      await injectAttachmentsIntoActiveTab(out.attachments, out.summary, 'ClipRelay')
    }
  } catch (err) {
    setStatus(`❌ 导出失败：${err instanceof Error ? err.message : String(err)}`)
  } finally {
    btn.disabled = false
  }
}

async function handleClipboardQuickInject(): Promise<void> {
  const btn = $<HTMLButtonElement>('btn-clip-quick-inject')
  btn.disabled = true
  try {
    let txt = ''
    if (isDemoMode) {
      // Demo: build quick output directly from current demo items or synthetic snippet
      const chosen = getChosenItems()
      if (chosen.length > 0) {
        await handleWorkbenchExport(false)
        return
      }
      txt = 'File: src/quick.ts\n```ts\nexport const quick = true\n```\n'
    } else {
      try {
        txt = await navigator.clipboard.readText()
      } catch {
        setManualPasteExpanded(true, true)
        setStatus('无法自动读取剪贴板，已展开手动粘贴框，请直接 Ctrl+V')
        return
      }
    }

    if (!txt?.trim()) {
      setStatus('剪贴板为空，请先从 ClipRelay 中转站或 IDE 复制内容')
      return
    }

    // 1. CR-ARCHIVE-V1 envelope (single-part or multi-part) -> coordinated by background
    if (probeArchiveEnvelope(txt).match) {
      const customName = $<HTMLInputElement>('pack-custom-name').value.trim()
      await pushArchivePartToBackground(txt, {
        intent: 'quick_inject',
        restoreMode: settings.restoreMode,
        customName
      })
      return
    }

    // 2. Classic BlockClip text (guard against ordinary logs/prose mentioning `File:`)
    if (estimateBlockClipForChat(txt, 1).match) {
      const parsed = parseBlockClipText(txt)
      let merged = mergeParsedFiles(parsed)
      if (merged.length > 0) {
        if (settings.skipBinaryPlaceholders) merged = merged.filter((m) => !m.isBinary)
        if (settings.excludeSensitiveByDefault) merged = merged.filter((m) => !m.isSensitive)
        if (merged.length === 0) {
          setStatus('剪贴板中仅有敏感/占位文件，请点「📋 读入工作台」手动勾选')
          return
        }
        const enc = new TextEncoder()
        const extracted: ExtractedZipFile[] = merged.map((m) => ({
          relativePath: m.relativePath,
          bytes: enc.encode(m.content),
          isBinary: m.isBinary,
          isMedia: m.isBinary,
          isSensitive: m.isSensitive,
          mimeType: 'text/plain',
          language: m.language,
          textContent: m.content
        }))
        const customName = $<HTMLInputElement>('pack-custom-name').value.trim()
        const restored = await buildRestoreAttachments(
          extracted,
          settings.restoreMode,
          customName,
          undefined,
          undefined,
          {
            maxAttachmentBytes: getMaxAttachmentBytes(),
            promptTemplate: getActivePromptTemplate()
          }
        )
        await injectAttachmentsIntoActiveTab(restored.attachments, restored.summary, 'BlockClip')
        return
      }
    }

    // 3. Plain text fallback -> check for secrets before silent injection when protection is enabled
    const plainScan = scanTextForSecrets(txt)
    if (settings.excludeSensitiveByDefault && plainScan.matchCount > 0) {
      setManualPasteExpanded(true, false)
      setPasteInputValue(txt)
      updatePlainTextControls()
      const rulesLabel = plainScan.rules.slice(0, 3).join(', ')
      setStatus(
        `⚠️ 检测到纯文本包含 ${plainScan.matchCount} 处密钥（${rulesLabel}），已拦截自动注入，可点击「一键脱敏」后发送`
      )
      return
    }
    const { fileName } = makeTextFileName(txt, '', settings.defaultTextExt, settings.smartFileName)
    const attachments = splitPlainTextAttachment(txt, fileName, getMaxAttachmentBytes())
    const summary =
      attachments.length > 1
        ? `${fileName} (按 ≤${settings.maxAttachmentSizeMb} MB 拆分为 ${attachments.length} 份)`
        : fileName
    await injectAttachmentsIntoActiveTab(attachments, summary, 'Text')
  } catch (err) {
    await syncPendingArchiveFromBackground()
    setStatus(`❌ 剪贴板解析失败：${err instanceof Error ? err.message : String(err)}`)
  } finally {
    btn.disabled = false
  }
}

async function handleMultipartNext(): Promise<void> {
  const btn = $<HTMLButtonElement>('btn-multipart-next')
  btn.disabled = true
  try {
    let txt: string
    try {
      txt = await navigator.clipboard.readText()
    } catch {
      setManualPasteExpanded(true, true)
      setStatus('无法自动读取剪贴板，已展开手动粘贴框，请直接 Ctrl+V 下一片')
      return
    }
    if (!txt?.trim()) {
      setStatus('剪贴板为空，请先复制归档下一片')
      return
    }
    if (!probeArchiveEnvelope(txt).match) {
      setStatus('剪贴板当前内容不是 ClipRelay 归档分片，请先复制下一片')
      return
    }
    // Omit intent so background preserves the pending transfer's recorded intent, restoreMode, and customName
    await pushArchivePartToBackground(txt)
  } catch (err) {
    await syncPendingArchiveFromBackground()
    setStatus(`❌ 分片解析失败：${err instanceof Error ? err.message : String(err)}`)
  } finally {
    btn.disabled = false
  }
}

async function handleReadClipboardIntoWorkbench(): Promise<void> {
  let txt: string
  try {
    txt = await navigator.clipboard.readText()
  } catch {
    setManualPasteExpanded(true, true)
    setStatus('自动读剪贴板受限，已展开手动粘贴框，请直接 Ctrl+V')
    return
  }

  if (!txt?.trim()) {
    setStatus('剪贴板为空')
    return
  }
  try {
    if (probeArchiveEnvelope(txt).match) {
      await importArchiveEnvelope(txt)
      return
    }
    const count = importBlockClipText(txt)
    if (count === 0) {
      setManualPasteExpanded(true, false)
      setPasteInputValue(txt)
      updatePlainTextControls()
      setStatus('已读取纯文本，可在下方设置文件名与后缀后直接注入或导出')
    }
  } catch (err) {
    await syncPendingArchiveFromBackground()
    setStatus(`❌ 解析失败：${err instanceof Error ? err.message : String(err)}`)
  }
}

async function handleCopyMergedMarkdown(): Promise<void> {
  const chosen = getChosenItems()
  if (chosen.length === 0) {
    setStatus('请先读入并至少勾选 1 个文件')
    return
  }
  const md = buildSingleMarkdownText(
    chosen.map((c) => ({
      relativePath: c.relativePath,
      language: c.language,
      content: c.textContent ?? '',
      isBinary: c.isBinary
    })),
    'ClipRelay Bundle'
  )
  try {
    await navigator.clipboard.writeText(md)
    setStatus(`✅ 已复制单文件 Markdown (${chosen.length} 文件 · ${formatBytes(utf8ByteLength(md))})`)
  } catch {
    setManualPasteExpanded(true, true)
    setPasteInputValue(md)
    updatePlainTextControls()
    setStatus('自动写剪贴板受限，已放入下方文本框供手动复制或直接注入')
  }
}

async function handleCopyXml(): Promise<void> {
  const chosen = getChosenItems()
  if (chosen.length === 0) {
    setStatus('请先读入并至少勾选 1 个文件')
    return
  }
  const fullTree = buildDirectoryTreeText(chosen.map((c) => c.relativePath))
  const instruction = resolveTemplateInstruction(getActivePromptTemplate(), {
    directory_tree: fullTree,
    file_count: chosen.length
  })
  const xml = buildSingleXmlText(
    chosen.map((c) => ({
      relativePath: c.relativePath,
      language: c.language,
      content: c.textContent ?? '',
      isBinary: c.isBinary
    })),
    { instruction }
  )
  try {
    await navigator.clipboard.writeText(xml)
    setStatus(`✅ 已复制结构化 XML (${chosen.length} 文件 · ${formatBytes(utf8ByteLength(xml))})`)
  } catch {
    setManualPasteExpanded(true, true)
    setPasteInputValue(xml)
    updatePlainTextControls()
    setStatus('自动写剪贴板受限，已放入下方文本框供手动复制或直接注入')
  }
}

async function tryParsePasteBox(): Promise<void> {
  const pasteInput = $<HTMLTextAreaElement>('bc-paste-input')
  const raw = pasteInput.value
  if (!raw.trim()) {
    $('plain-text-controls').classList.add('hidden')
    return
  }
  try {
    if (probeArchiveEnvelope(raw).match) {
      const outcome = await importArchiveEnvelope(raw)
      if (outcome !== 'error') {
        setPasteInputValue('')
        $('plain-text-controls').classList.add('hidden')
      }
      return
    }
    const count = importBlockClipText(raw)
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

async function handlePlainTextAction(downloadOnly: boolean): Promise<void> {
  const text = $<HTMLTextAreaElement>('bc-paste-input').value
  if (!text.trim()) {
    setStatus('请先粘贴文本内容')
    return
  }
  const customName = $<HTMLInputElement>('text-custom-name').value.trim()
  const ext = $<HTMLSelectElement>('text-ext-select').value || settings.defaultTextExt
  const { fileName } = makeTextFileName(text, customName, ext, settings.smartFileName)
  const attachments = splitPlainTextAttachment(text, fileName, getMaxAttachmentBytes())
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
  if (isDemoMode) {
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
  await injectAttachmentsIntoActiveTab(attachments, summary, 'Text')
}

function activateTab(tabName: string): void {
  document.querySelectorAll<HTMLButtonElement>('.tabs .tab').forEach((t) => {
    const active = t.dataset.tab === tabName
    t.classList.toggle('active', active)
    if (active) t.setAttribute('aria-current', 'page')
    else t.removeAttribute('aria-current')
  })
  document.querySelectorAll<HTMLElement>('.tab-panel').forEach((p) => {
    p.classList.toggle('active', p.id === `panel-${tabName}`)
  })
  if (tabName === 'library') {
    void refreshLocalLibrary('tab', true)
  }
}

function libKindLabel(kind: NativeDbItemSummary['kind']): string {
  switch (kind) {
    case 'archive':
      return '归档'
    case 'code':
      return '代码'
    case 'image':
      return '图片'
    case 'file':
      return '文件'
    default:
      return '文本'
  }
}

function libTintClass(kind: NativeDbItemSummary['kind']): string {
  switch (kind) {
    case 'archive':
    case 'code':
      return 'tint-blue'
    case 'image':
      return 'tint-teal'
    case 'file':
      return 'tint-amber'
    default:
      return 'tint-gray'
  }
}

function setLibraryTechnicalDetails(lines: string[]): void {
  const detailsBody = document.getElementById('lib-tech-details-body')
  if (!detailsBody) return
  detailsBody.textContent = lines.filter((line) => line.trim().length > 0).join('\n') || '暂无连接诊断信息'
}

function updateSiteStatusUi(status: ActiveTabStatus): void {
  const pill = document.getElementById('site-status')
  const textEl = document.getElementById('site-status-text')
  if (!pill || !textEl) return
  pill.dataset.state = status.state
  textEl.textContent = status.label
  pill.title = status.detail
  pill.setAttribute('aria-label', `${status.label}：${status.detail}`)
}

function updateLibraryBridgeUi(status: NativeBridgeStatus): void {
  libConnected = status.connected
  if (status.extensionId) {
    libExtensionId = status.extensionId
  }
  const pill = $('lib-bridge-pill')
  const textEl = $('lib-bridge-text')
  const hintEl = $('lib-setup-hint')
  if (status.connected) {
    pill.dataset.state = 'ready'
    const nextPillText = status.dbExists ? '已连接 ClipRelay 桌面端' : '已连接（等待首次保存内容）'
    if (textEl.textContent !== nextPillText) {
      textEl.textContent = nextPillText
    }
    hintEl.classList.add('hidden')
    const diagLines = [
      '连接状态：已连接',
      status.version ? `桌面端版本：${status.version}` : '',
      status.dbPath ? `本地资料库路径：${status.dbPath}` : '',
      status.extensionId ? `当前浏览器 ID：${status.extensionId}` : ''
    ]
    setLibraryTechnicalDetails(diagLines)
  } else {
    const copy = describeNativeBridgeError(status)
    pill.dataset.state = 'idle'
    if (textEl.textContent !== copy.pillText) {
      textEl.textContent = copy.pillText
    }
    hintEl.classList.remove('hidden')
    const diagLines = [
      '连接状态：未连接',
      status.errorCode ? `错误分类：${status.errorCode}` : '',
      status.diagnosticDetail || status.error ? `诊断详情：${status.diagnosticDetail || status.error}` : '',
      status.extensionId ? `当前浏览器 ID：${status.extensionId}` : ''
    ]
    setLibraryTechnicalDetails(diagLines)
  }
}

function cancelPendingLibrarySearchTimer(): void {
  if (libSearchTimer !== null) {
    clearTimeout(libSearchTimer)
    libSearchTimer = null
  }
}

function resetLocalLibraryFilters(): void {
  cancelPendingLibrarySearchTimer()
  const searchInput = $<HTMLInputElement>('lib-search-input')
  restoreFocusIfContained(document.getElementById('lib-item-list'), [searchInput])
  searchInput.value = ''
  $<HTMLSelectElement>('lib-kind-select').value = 'all'
  void refreshLocalLibrary('reset', true)
}

function renderLocalLibraryLoadingPlaceholder(listEl: HTMLElement): void {
  const placeholder = document.createElement('div')
  placeholder.className = 'lib-loading-placeholder'
  placeholder.setAttribute('aria-hidden', 'true')
  for (let i = 0; i < 3; i++) {
    const row = document.createElement('div')
    row.className = 'lib-skeleton-row'
    const tile = document.createElement('span')
    tile.className = 'lib-skeleton-tile'
    const lines = document.createElement('div')
    lines.className = 'lib-skeleton-lines'
    const titleLine = document.createElement('div')
    titleLine.className = 'lib-skeleton-line lib-skeleton-line-title'
    const metaLine = document.createElement('div')
    metaLine.className = 'lib-skeleton-line lib-skeleton-line-meta'
    lines.appendChild(titleLine)
    lines.appendChild(metaLine)
    row.appendChild(tile)
    row.appendChild(lines)
    placeholder.appendChild(row)
  }
  listEl.appendChild(placeholder)
}

function renderLocalLibraryList(snapshot: LocalLibraryStateSnapshot = libController.getSnapshot()): void {
  const listEl = $('lib-item-list')
  listEl.innerHTML = ''
  if (snapshot.loading && snapshot.items.length === 0) {
    renderLocalLibraryLoadingPlaceholder(listEl)
    return
  }
  if (snapshot.items.length === 0) {
    const emptyState = resolveLocalLibraryEmptyState(snapshot)
    const empty = document.createElement('div')
    empty.className = 'empty-state'
    empty.dataset.emptyKind = emptyState.kind

    const titleEl = document.createElement('div')
    titleEl.className = 'lib-empty-title'
    titleEl.textContent = emptyState.title
    const hintEl = document.createElement('div')
    hintEl.className = 'lib-empty-hint'
    hintEl.textContent = emptyState.hint
    empty.appendChild(titleEl)
    empty.appendChild(hintEl)

    if (emptyState.showReset) {
      const actionsEl = document.createElement('div')
      actionsEl.className = 'lib-empty-actions'
      const resetBtn = document.createElement('button')
      resetBtn.id = 'btn-lib-reset-filter'
      resetBtn.type = 'button'
      resetBtn.className = 'btn btn-secondary btn-sm lib-reset-filter-btn'
      resetBtn.textContent = '重置筛选'
      resetBtn.addEventListener('click', () => {
        resetLocalLibraryFilters()
      })
      actionsEl.appendChild(resetBtn)
      empty.appendChild(actionsEl)
    }

    listEl.appendChild(empty)
    return
  }

  for (const item of snapshot.items) {
    const row = document.createElement('div')
    row.className = 'lib-item-row'

    const main = document.createElement('div')
    main.className = 'lib-item-main'

    const tile = document.createElement('span')
    tile.className = `tile tile-sm ${libTintClass(item.kind)}`
    tile.textContent = item.kind === 'image' ? '图' : item.kind === 'file' ? '件' : item.kind === 'text' ? '文' : '档'

    const textBox = document.createElement('div')
    textBox.className = 'lib-item-text'

    const title = document.createElement('div')
    title.className = 'lib-item-title'
    title.title = item.title
    title.textContent = `${item.pinned ? '★ ' : ''}${item.title}`

    const meta = document.createElement('div')
    meta.className = 'lib-item-meta tabular'
    const tokenPart =
      typeof item.estimated_tokens === 'number' && item.estimated_tokens > 0
        ? ` · ${formatTokens(item.estimated_tokens)}`
        : ''
    meta.textContent = `${libKindLabel(item.kind)} · ${formatBytes(item.raw_size)} · ${item.file_count} 文件${tokenPart}`

    textBox.appendChild(title)
    textBox.appendChild(meta)
    main.appendChild(tile)
    main.appendChild(textBox)

    const actions = document.createElement('div')
    actions.className = 'lib-item-actions'

    const hasRedactedMarker = item.title.includes('[REDACTED:') || (item.preview_text ?? '').includes('[REDACTED:')
    const actionLabels = formatLocalLibraryRowActionLabels(item.title, hasRedactedMarker)
    const injectBtn = document.createElement('button')
    injectBtn.type = 'button'
    injectBtn.className = 'btn btn-primary btn-sm'
    injectBtn.dataset.redactSecrets = hasRedactedMarker ? '1' : '0'
    injectBtn.textContent = hasRedactedMarker ? '脱敏注入' : '注入'
    injectBtn.setAttribute('aria-label', actionLabels.inject)
    injectBtn.title = hasRedactedMarker
      ? '该条目含疑似密钥：出站自动脱敏后注入当前 AI 对话（不修改本地原件）'
      : '按当前还原模式直接注入当前 AI 对话'
    injectBtn.addEventListener('click', () => {
      void handleLocalLibraryExport(item, 'inject', injectBtn, injectBtn.dataset.redactSecrets === '1')
    })

    const loadBtn = document.createElement('button')
    loadBtn.type = 'button'
    loadBtn.className = 'btn btn-secondary btn-sm'
    loadBtn.textContent = '工作台'
    loadBtn.setAttribute('aria-label', actionLabels.load)
    loadBtn.title = '载入工作台预览、筛选文件或一键脱敏'
    loadBtn.addEventListener('click', () => {
      void handleLocalLibraryExport(item, 'workbench', loadBtn, false)
    })

    actions.appendChild(injectBtn)
    actions.appendChild(loadBtn)

    row.appendChild(main)
    row.appendChild(actions)
    listEl.appendChild(row)
  }
}

function syncLocalLibraryAnnouncements(snapshot: LocalLibraryStateSnapshot): void {
  const statusAnnouncer = document.getElementById('lib-status-announcer')
  const errorAnnouncer = document.getElementById('lib-error-announcer')
  const announcement = formatLocalLibraryAnnouncement(snapshot)

  if (!announcement) {
    if (statusAnnouncer && statusAnnouncer.textContent !== '') {
      statusAnnouncer.textContent = ''
    }
    if (errorAnnouncer && errorAnnouncer.textContent !== '') {
      errorAnnouncer.textContent = ''
    }
    return
  }

  if (announcement.politeness === 'assertive') {
    if (statusAnnouncer && statusAnnouncer.textContent !== '') {
      statusAnnouncer.textContent = ''
    }
    if (errorAnnouncer) {
      if (snapshot.trigger === 'manual' || errorAnnouncer.textContent !== announcement.text) {
        errorAnnouncer.textContent = ''
        errorAnnouncer.textContent = announcement.text
      }
    }
    return
  }

  if (errorAnnouncer && errorAnnouncer.textContent !== '') {
    errorAnnouncer.textContent = ''
  }
  if (statusAnnouncer) {
    if (snapshot.trigger === 'manual' && statusAnnouncer.textContent === announcement.text) {
      statusAnnouncer.textContent = ''
      statusAnnouncer.textContent = announcement.text
    } else if (statusAnnouncer.textContent !== announcement.text) {
      statusAnnouncer.textContent = announcement.text
    }
  }
}

function applyLocalLibrarySnapshot(snapshot: LocalLibraryStateSnapshot): void {
  libItems = snapshot.items
  libConnected = snapshot.connected

  const listEl = $('lib-item-list')
  listEl.setAttribute('aria-busy', snapshot.loading ? 'true' : 'false')
  listEl.classList.toggle('is-loading', snapshot.loading && snapshot.items.length > 0)

  const refreshBtn = $<HTMLButtonElement>('btn-lib-refresh')
  refreshBtn.setAttribute('aria-disabled', snapshot.loading ? 'true' : 'false')
  refreshBtn.setAttribute('aria-busy', snapshot.loading ? 'true' : 'false')
  refreshBtn.classList.toggle('is-busy', snapshot.loading)
  refreshBtn.textContent = snapshot.loading ? '刷新中…' : '刷新'

  const countLabelEl = $('lib-count-label')
  const nextCountLabel = formatLocalLibraryCountLabel(snapshot)
  if (countLabelEl.textContent !== nextCountLabel) {
    countLabelEl.textContent = nextCountLabel
  }
  syncLocalLibraryAnnouncements(snapshot)

  if (!snapshot.connected && !snapshot.loading) {
    $('lib-db-meta').textContent = '等待连接'
  } else if (snapshot.stats) {
    $('lib-db-meta').textContent =
      `总计 ${snapshot.stats.total_items} 条 · ${formatBytes(snapshot.stats.total_stored_bytes)}`
  }

  if (snapshot.technicalDetails) {
    setLibraryTechnicalDetails(snapshot.technicalDetails)
  }

  // Keep existing items visible during subsequent filter/search refreshes to avoid empty flashes and layout shift.
  if (snapshot.loading && snapshot.items.length > 0) {
    return
  }
  renderLocalLibraryList(snapshot)
}

const libController = new LocalLibraryQueryController(
  {
    getStatus: () => sendRuntimeMessage<{ ok: boolean; status?: NativeBridgeStatus }>({ type: 'bg:nativeStatus' }),
    listItems: ({ kind, query }) =>
      sendRuntimeMessage<BgNativeListResponse>({
        type: 'bg:nativeListItems',
        kind,
        query
      })
  },
  {
    onStateChange: (snapshot) => applyLocalLibrarySnapshot(snapshot),
    onStatusUpdate: (status) => updateLibraryBridgeUi(status),
    onUserMessage: (message) => setStatus(message)
  }
)

async function refreshLocalLibrary(trigger: LocalLibraryRefreshTrigger = 'tab', silent?: boolean): Promise<void> {
  if (isDemoMode) return
  if (trigger === 'manual' || trigger === 'filter' || trigger === 'reset') {
    cancelPendingLibrarySearchTimer()
  }
  const query = $<HTMLInputElement>('lib-search-input').value.trim()
  const kind = $<HTMLSelectElement>('lib-kind-select').value || 'all'
  await libController.refresh({
    trigger,
    filter: { query, kind },
    silent
  })
}

async function handleLocalLibraryExport(
  item: NativeDbItemSummary,
  intent: 'inject' | 'workbench',
  btn: HTMLButtonElement,
  redactSecrets = false
): Promise<void> {
  btn.disabled = true
  setStatus(
    intent === 'inject'
      ? redactSecrets
        ? `正在对「${item.title}」出站脱敏并注入…`
        : `正在从本地库读取并注入「${item.title}」…`
      : `正在将「${item.title}」载入工作台…`
  )
  try {
    const res = await sendRuntimeMessage<BgNativeExportResponse>({
      type: 'bg:nativeExportItems',
      itemIds: [item.id],
      intent,
      restoreMode: settings.restoreMode,
      ...(redactSecrets ? { redactSecrets: true } : {})
    })
    if (!res?.ok) {
      const errMsg = res?.error || '未知错误'
      const blockedBySecretScan = Boolean(
        res?.blockedBySecretScan ||
          res?.injectResult?.blockedBySecretScan ||
          errMsg.includes('敏感密钥') ||
          errMsg.includes('一键脱敏')
      )
      if (blockedBySecretScan) {
        clearRecoveryActions()
      }
      if (intent === 'inject' && !redactSecrets && blockedBySecretScan) {
        btn.dataset.redactSecrets = '1'
        btn.textContent = '脱敏注入'
        btn.setAttribute('aria-label', formatLocalLibraryRowActionLabels(item.title, true).inject)
        btn.title = '点击出站脱敏后注入（不修改本地原件）'
        setStatus(`⚠️ ${errMsg} — 可再次点击「脱敏注入」直接脱敏发送，或点击「工作台」预览`)
        return
      }
      setStatus(`❌ 本地库操作失败：${errMsg}`)
      return
    }

    if (intent === 'inject') {
      const inj = res.injectResult
      if (inj?.ok) {
        clearRecoveryActions()
        setStatus(
          `✅ 已从本地库注入 ${inj.injectedCount ?? inj.attachmentCount ?? 1} 个附件 (${inj.summary || item.title})`
        )
      } else {
        try {
          const recoveryPayload = await reconstructNativeExportRecoveryPayload(
            res,
            item.title,
            settings,
            readWorkbenchZipFromBgResponse
          )
          if (recoveryPayload) {
            showRecoveryActions(recoveryPayload.attachments, recoveryPayload.summary, recoveryPayload.sourceLabel)
          } else {
            clearRecoveryActions()
          }
        } catch {
          clearRecoveryActions()
        }
        setStatus(`❌ 注入失败：${inj?.error || '当前标签页未接收附件'}`)
      }
      return
    }

    if (res.isPlainText) {
      const rawText = res.text || ''
      if (!rawText.trim()) {
        setStatus(`⚠️ 纯文本「${item.title}」内容为空，未加入工作台`)
        return
      }
      const preferredTitle = (res.archiveName || item.title || '').trim()
      const entry = createPlainTextWorkbenchItem(rawText, preferredTitle, settings.defaultTextExt)
      lastArchiveSource = null
      mergeIntoWorkbench([entry])
      activateTab('pack')
      setStatus(`✅ 已将纯文本「${item.title}」作为 ${entry.relativePath} 载入工作台（当前共 ${items.length} 个）`)
      return
    }

    const zipBytes = await readWorkbenchZipFromBgResponse(res)
    await loadZipBytesIntoWorkbench(zipBytes, res.archiveName || item.title)
    activateTab('pack')
  } catch (err) {
    setStatus(`❌ 本地库导出失败：${err instanceof Error ? err.message : String(err)}`)
  } finally {
    btn.disabled = false
  }
}

function setSwitchChecked(id: string, checked: boolean): void {
  const el = $<HTMLInputElement>(id)
  el.checked = checked
  el.setAttribute('aria-checked', checked ? 'true' : 'false')
}

function applySettingsToControls(animateTheme = false, themeOrigin: HTMLElement | null = null): void {
  syncModeUi(animateTheme, themeOrigin)
  $<HTMLSelectElement>('set-upload-mode').value = settings.uploadMode
  setSwitchChecked('set-auto-long', settings.autoInterceptLongText)
  const thresholdInput = $<HTMLInputElement>('set-threshold')
  if (document.activeElement !== thresholdInput) {
    thresholdInput.value = String(settings.longTextThreshold)
  }
  setSwitchChecked('set-auto-bc', settings.autoInterceptBlockClip)
  setSwitchChecked('set-smart-name', settings.smartFileName)
  setSwitchChecked('set-exclude-sensitive', settings.excludeSensitiveByDefault)
  setSwitchChecked('set-skip-binary', settings.skipBinaryPlaceholders)
  $<HTMLSelectElement>('text-ext-select').value = settings.defaultTextExt
}

async function syncSettingsToUi(): Promise<void> {
  if (!isDemoMode) {
    try {
      // Read directly from extension storage.local (never depends on MV3 service worker wakeup!)
      settings = await loadSettings()
    } catch {
      try {
        const res = await sendRuntimeMessage<{ ok: boolean; settings?: ExtensionSettings }>({ type: 'bg:getSettings' })
        if (res?.settings) settings = res.settings
      } catch {}
    }
  }
  applySettingsToControls(false)
}

let settingsSaveQueue: Promise<void> = Promise.resolve()
let pendingSettingsSaves = 0

async function persistSettings(
  patch: Partial<ExtensionSettings>,
  uiOpts: { animateTheme?: boolean; themeOrigin?: HTMLElement | null } = {}
): Promise<void> {
  settings = { ...settings, ...patch }
  syncModeUi(Boolean(uiOpts.animateTheme), uiOpts.themeOrigin ?? null)
  if (isDemoMode) {
    const modeLabel =
      settings.restoreMode === 'zip'
        ? '完整目录树 .zip'
        : settings.restoreMode === 'hybrid_xml'
          ? '代码 .xml + 媒体独立附件'
          : '代码 .md + 媒体独立附件'
    setStatus(`设置已保存（默认还原模式：${modeLabel}）`)
    return
  }

  pendingSettingsSaves++
  settingsSaveQueue = settingsSaveQueue.then(async () => {
    try {
      // Persist directly to storage.local so closing the sidepanel immediately never loses changes,
      // and proactively broadcast the fresh snapshot to open tabs for immediate paste consistency.
      settings = await saveSettings(patch)
      applySettingsToControls(false)
      void sendRuntimeMessage({ type: 'bg:broadcastSettings', settings }).catch(() => {})
      const modeLabel = settings.restoreMode === 'zip' ? '完整目录树 .zip' : '代码 .md + 媒体独立附件'
      setStatus(`设置已保存（默认还原模式：${modeLabel}）`)
    } catch (err) {
      setStatus(`❌ 设置保存失败：${err instanceof Error ? err.message : String(err)}`)
    } finally {
      pendingSettingsSaves = Math.max(0, pendingSettingsSaves - 1)
    }
  })
  await settingsSaveQueue
}

function bindEvents(): void {
  document.querySelectorAll<HTMLButtonElement>('.tabs .tab').forEach((btn) => {
    btn.addEventListener('click', () => activateTab(btn.dataset.tab || 'pack'))
  })

  $('btn-clear-workbench').addEventListener('click', () => {
    clearWorkbenchList()
  })

  const undoBar = $('status-undo-bar')
  undoBar.addEventListener('mouseenter', () => {
    undoBarPointerHovered = true
    syncClearUndoPauseState()
  })
  undoBar.addEventListener('mouseleave', () => {
    undoBarPointerHovered = false
    syncClearUndoPauseState()
  })
  undoBar.addEventListener('focusin', () => {
    undoBarFocusWithin = true
    syncClearUndoPauseState()
  })
  undoBar.addEventListener('focusout', (ev) => {
    const next = ev.relatedTarget
    undoBarFocusWithin = next instanceof Node && undoBar.contains(next)
    syncClearUndoPauseState()
  })

  $('btn-undo-clear').addEventListener('click', () => {
    undoClearWorkbenchList()
  })

  $('btn-undo-dismiss').addEventListener('click', () => {
    hideClearUndoBar()
  })

  $('btn-recovery-retry').addEventListener('click', () => {
    if (injectingAttachments) return
    const payload = recoveryState.take()
    if (!payload) return
    const retryBtn = $<HTMLButtonElement>('btn-recovery-retry')
    retryBtn.disabled = true
    void injectAttachmentsIntoActiveTab(payload.attachments, payload.summary, payload.sourceLabel).finally(() => {
      retryBtn.disabled = false
    })
  })

  $('btn-recovery-download').addEventListener('click', () => {
    const payload = recoveryState.take()
    clearRecoveryActions()
    if (!payload) return
    for (const att of payload.attachments) {
      triggerDownload(att.bytes, att.fileName, att.mimeType)
    }
    setStatus(`✅ 已下载 ${payload.attachments.length} 个文件 (${payload.summary})`)
  })

  $('btn-recovery-dismiss').addEventListener('click', () => {
    clearRecoveryActions()
  })

  $('btn-clip-quick-inject').addEventListener('click', () => void handleClipboardQuickInject())
  $('btn-paste-bc').addEventListener('click', () => void handleReadClipboardIntoWorkbench())
  $('btn-toggle-manual-paste').addEventListener('click', () => {
    const isHidden = $('bc-paste-wrap').classList.contains('hidden')
    setManualPasteExpanded(isHidden, isHidden)
  })
  $('btn-multipart-next').addEventListener('click', () => void handleMultipartNext())
  $('btn-multipart-cancel').addEventListener('click', () => {
    void clearPendingArchiveInBackground(currentPendingArchive?.id).then(() => {
      setStatus('已取消分片接收')
    })
  })

  const pasteInput = $<HTMLTextAreaElement>('bc-paste-input')
  pasteInput.addEventListener('paste', () => {
    setTimeout(() => void tryParsePasteBox(), 30)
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
    void tryParsePasteBox()
  })
  $('btn-clear-paste').addEventListener('click', () => {
    pasteInput.value = ''
    plainTextBeforeRedaction = null
    $('plain-text-controls').classList.add('hidden')
  })
  $('btn-add-raw-as-file').addEventListener('click', () => addPlainTextAsSingleWorkbenchFile(pasteInput.value))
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
  $('btn-inject-text').addEventListener('click', () => void handlePlainTextAction(false))
  $('btn-download-text').addEventListener('click', () => void handlePlainTextAction(true))

  $('btn-select-all').addEventListener('click', () => {
    for (const it of items) uncheckedIds.delete(it.id)
    renderFileList()
  })
  $('btn-select-none').addEventListener('click', () => {
    for (const it of items) {
      if (uncheckedIds.has(it.id)) uncheckedIds.delete(it.id)
      else uncheckedIds.add(it.id)
    }
    renderFileList()
  })
  const redactSensitiveBtn = $('btn-redact-sensitive')
  redactSensitiveBtn.addEventListener('click', () => {
    const shouldRestoreFocus = document.activeElement === redactSensitiveBtn
    const encoder = new TextEncoder()
    let totalRedacted = 0
    let redactedFiles = 0
    for (const it of items) {
      if (it.isBinary || it.textContent === undefined || (it.secretMatchCount ?? 0) === 0) continue
      const res = redactSecretsInText(it.textContent)
      if (res.matchCount > 0) {
        totalRedacted += res.matchCount
        redactedFiles++
        const wasUnchecked = uncheckedIds.has(it.id)
        if (!it.originalBeforeRedaction) {
          it.originalBeforeRedaction = {
            textContent: it.textContent,
            bytes: it.bytes,
            estimatedTokens: it.estimatedTokens,
            secretMatchCount: it.secretMatchCount ?? 0,
            secretRules: [...(it.secretRules ?? [])],
            isSensitive: it.isSensitive,
            wasUnchecked
          }
        }
        it.textContent = res.redactedText
        it.bytes = encoder.encode(res.redactedText)
        it.estimatedTokens = estimateTokens(res.redactedText)
        it.secretMatchCount = 0
        it.secretRules = []
        it.isSensitive = isSensitivePath(it.relativePath)
        if (!it.isSensitive) {
          uncheckedIds.delete(it.id)
        }
      }
    }
    if (totalRedacted > 0) {
      lastArchiveSource = null
      renderFileList()
      setStatus(`✅ 已一键脱敏 ${redactedFiles} 个文件中的 ${totalRedacted} 处密钥（仅修改发送副本，可随时撤销）`)
      if (shouldRestoreFocus && needsFocusHandoff(redactSensitiveBtn)) {
        focusFirstVisible([
          document.getElementById('btn-undo-redact-sensitive'),
          document.getElementById('btn-exclude-sensitive'),
          document.getElementById('btn-select-all')
        ])
      }
    }
  })
  const undoRedactSensitiveBtn = $('btn-undo-redact-sensitive')
  undoRedactSensitiveBtn.addEventListener('click', () => {
    const shouldRestoreFocus = document.activeElement === undoRedactSensitiveBtn
    let restoredFiles = 0
    for (const it of items) {
      const backup = it.originalBeforeRedaction
      if (!backup) continue
      it.textContent = backup.textContent
      it.bytes = backup.bytes
      it.estimatedTokens = backup.estimatedTokens
      it.secretMatchCount = backup.secretMatchCount
      it.secretRules = backup.secretRules
      it.isSensitive = backup.isSensitive
      if (backup.wasUnchecked) {
        uncheckedIds.add(it.id)
      }
      it.originalBeforeRedaction = undefined
      restoredFiles++
    }
    if (restoredFiles > 0) {
      lastArchiveSource = null
      renderFileList()
      setStatus(`已撤销 ${restoredFiles} 个文件的出站脱敏，恢复原始内容`)
      if (shouldRestoreFocus && needsFocusHandoff(undoRedactSensitiveBtn)) {
        focusFirstVisible([
          document.getElementById('btn-redact-sensitive'),
          document.getElementById('btn-exclude-sensitive'),
          document.getElementById('btn-select-all')
        ])
      }
    }
  })
  const excludeSensitiveBtn = $('btn-exclude-sensitive')
  excludeSensitiveBtn.addEventListener('click', () => {
    const shouldRestoreFocus = document.activeElement === excludeSensitiveBtn
    for (const it of items) {
      if (it.isSensitive) uncheckedIds.add(it.id)
    }
    renderFileList()
    if (shouldRestoreFocus && needsFocusHandoff(excludeSensitiveBtn)) {
      focusFirstVisible([
        document.getElementById('btn-redact-sensitive'),
        document.getElementById('btn-undo-redact-sensitive'),
        document.getElementById('btn-select-all')
      ])
    }
  })

  document.querySelectorAll<HTMLButtonElement>('#mode-segmented .seg-item').forEach((btn) => {
    btn.addEventListener('click', () => {
      const rawMode = btn.dataset.mode
      const mode: RestoreMode = rawMode === 'hybrid_md' || rawMode === 'hybrid_xml' ? rawMode : 'zip'
      void persistSettings({ restoreMode: mode })
    })
  })

  const templateSelect = document.getElementById('prompt-template-select') as HTMLSelectElement | null
  const templateEditor = document.getElementById('custom-template-editor')
  const toggleTemplateBtn = document.getElementById('btn-toggle-template-editor')
  templateSelect?.addEventListener('change', () => {
    const nextId = templateSelect.value || 'none'
    const selectedCustom = settings.customPromptTemplates.find((t) => t.id === nextId) ?? null
    if (templateEditor && !templateEditor.classList.contains('hidden')) {
      populateCustomTemplateEditor(selectedCustom)
    }
    void persistSettings({ activePromptTemplateId: nextId })
  })

  toggleTemplateBtn?.addEventListener('click', () => {
    if (!templateEditor) return
    const nextExpanded = templateEditor.classList.contains('hidden')
    templateEditor.classList.toggle('hidden', !nextExpanded)
    toggleTemplateBtn.setAttribute('aria-expanded', nextExpanded ? 'true' : 'false')
    if (nextExpanded) {
      const activeCustom = settings.customPromptTemplates.find((t) => t.id === settings.activePromptTemplateId) ?? null
      populateCustomTemplateEditor(activeCustom)
    }
  })

  document.getElementById('btn-new-custom-template')?.addEventListener('click', () => {
    populateCustomTemplateEditor(null)
    document.getElementById('custom-template-name')?.focus()
  })

  document.getElementById('btn-save-custom-template')?.addEventListener('click', () => {
    const nameInput = document.getElementById('custom-template-name') as HTMLInputElement | null
    const bodyInput = document.getElementById('custom-template-body') as HTMLTextAreaElement | null
    if (!nameInput || !bodyInput) return
    const name = nameInput.value.trim()
    const body = bodyInput.value.trim()
    if (!name || !body) {
      setStatus('请填写自定义模板名称与内容')
      return
    }
    const editingId = nameInput.dataset.editingId?.trim()
    const id = editingId || `custom_${Date.now()}`
    const nextList = settings.customPromptTemplates.filter((t) => t.id !== id)
    nextList.push({
      id,
      name,
      instructions: body,
      template: body,
      builtin: false
    })
    void persistSettings({
      customPromptTemplates: nextList,
      activePromptTemplateId: id
    })
    if (templateEditor && toggleTemplateBtn) {
      templateEditor.classList.add('hidden')
      toggleTemplateBtn.setAttribute('aria-expanded', 'false')
    }
    setStatus(`✅ 已保存并启用自定义模板「${name}」`)
  })

  document.getElementById('btn-delete-custom-template')?.addEventListener('click', () => {
    const nameInput = document.getElementById('custom-template-name') as HTMLInputElement | null
    const editingId = nameInput?.dataset.editingId?.trim() || settings.activePromptTemplateId
    const existing = settings.customPromptTemplates.find((t) => t.id === editingId)
    if (!existing) return
    const nextList = settings.customPromptTemplates.filter((t) => t.id !== editingId)
    const nextActive = settings.activePromptTemplateId === editingId ? 'none' : settings.activePromptTemplateId
    populateCustomTemplateEditor(null)
    void persistSettings({
      customPromptTemplates: nextList,
      activePromptTemplateId: nextActive
    })
    setStatus(`已删除自定义模板「${existing.name}」`)
  })

  if (!isDemoMode) {
    extApi?.runtime?.onMessage?.addListener?.((msg: SidepanelEvent) => {
      if (msg?.type === 'sp:pendingArchiveUpdated') {
        updateMultipartBanner(msg.pending ?? null)
      } else if (msg?.type === 'sp:nativeDbChanged') {
        if (libRefreshTimer !== null) clearTimeout(libRefreshTimer)
        libRefreshTimer = setTimeout(() => {
          libRefreshTimer = null
          const libPanelActive = $('panel-library').classList.contains('active')
          if (libPanelActive) {
            void refreshLocalLibrary('db_changed', true)
          }
        }, 300)
      } else if (msg?.type === 'sp:nativePushResult') {
        setStatus(msg.ok ? `✅ ${msg.summary}` : `❌ ${msg.summary}`)
      } else if (msg?.type === 'sp:activeTabChanged' && msg.status) {
        const eventWindowId = msg.windowId ?? msg.status.windowId
        if (shouldApplyActiveTabStatusEvent(eventWindowId, sidepanelWindowId)) {
          siteStatusRevision++
          updateSiteStatusUi(msg.status)
        }
      }
    })
  }

  // Local SQLite Library Tab controls
  const libRefreshBtn = $<HTMLButtonElement>('btn-lib-refresh')
  libRefreshBtn.addEventListener('click', () => {
    if (libRefreshBtn.getAttribute('aria-disabled') === 'true' || libController.getSnapshot().loading) {
      return
    }
    void refreshLocalLibrary('manual', false)
  })
  $('lib-kind-select').addEventListener('change', () => void refreshLocalLibrary('filter', true))
  $('lib-search-input').addEventListener('input', () => {
    cancelPendingLibrarySearchTimer()
    libSearchTimer = setTimeout(() => {
      libSearchTimer = null
      void refreshLocalLibrary('search', true)
    }, 220)
  })
  $('btn-copy-ext-id').addEventListener('click', async () => {
    let extId = libExtensionId
    if (!extId && !isDemoMode) {
      try {
        const res = await sendRuntimeMessage<{ ok: boolean; extensionId?: string }>({ type: 'bg:getExtensionId' })
        extId = res?.extensionId || ''
      } catch {}
    }
    if (!extId) {
      setStatus('❌ 未获取到当前浏览器扩展 ID')
      return
    }
    try {
      await navigator.clipboard.writeText(extId)
      setStatus(`✅ 已复制浏览器 ID (${extId})，请打开 ClipRelay 桌面端「设置 → 浏览器连接」粘贴并连接`)
    } catch {
      setStatus(`扩展 ID：${extId}`)
    }
  })

  // macOS Light / Dark / Auto theme controls with View Transitions (Style A circular reveal + crossfade)
  const themeToggleBtn = $('btn-theme-toggle')
  themeToggleBtn.addEventListener('click', () => {
    const currentEffective = resolveEffectiveTheme(settings.themeMode)
    const targetEffective: 'light' | 'dark' = currentEffective === 'dark' ? 'light' : 'dark'
    const systemEffective: 'light' | 'dark' = prefersDarkMedia?.matches ? 'dark' : 'light'
    const nextMode: ThemeMode = targetEffective === systemEffective ? 'system' : targetEffective
    void persistSettings({ themeMode: nextMode }, { animateTheme: true, themeOrigin: themeToggleBtn })
  })
  document.querySelectorAll<HTMLButtonElement>('#theme-segmented .seg-item').forEach((btn) => {
    btn.addEventListener('click', () => {
      const choice = btn.dataset.themeChoice
      const nextMode: ThemeMode = choice === 'light' || choice === 'dark' ? choice : 'system'
      void persistSettings({ themeMode: nextMode }, { animateTheme: true })
    })
  })
  prefersDarkMedia?.addEventListener?.('change', () => {
    if (settings.themeMode === 'system') applyThemeWithTransition('system', null)
  })
  extApi?.storage?.onChanged?.addListener?.((changes: Record<string, any>, areaName?: string) => {
    if (areaName && areaName !== 'local') return
    if (pendingSettingsSaves > 0) return
    const next = changes?.[SETTINGS_STORAGE_KEY]?.newValue
    if (next) {
      const parsed = sanitizeSettings(next)
      const themeChanged = resolveEffectiveTheme(parsed.themeMode) !== resolveEffectiveTheme(settings.themeMode)
      settings = parsed
      applySettingsToControls(themeChanged)
    }
  })

  // Single-attachment size limit presets & custom input (0 = unlimited)
  let limitTimer: ReturnType<typeof setTimeout> | null = null
  const saveLimitNow = () => {
    if (limitTimer !== null) {
      clearTimeout(limitTimer)
      limitTimer = null
    }
    const rawVal = Number($<HTMLInputElement>('set-max-attachment-mb').value)
    if (Number.isFinite(rawVal) && rawVal >= 0) {
      const clamped = Math.max(0, Math.min(500, Math.round(rawVal)))
      void persistSettings({ maxAttachmentSizeMb: clamped })
    }
  }
  $('set-max-attachment-mb').addEventListener('change', saveLimitNow)
  $('set-max-attachment-mb').addEventListener('input', () => {
    if (limitTimer !== null) clearTimeout(limitTimer)
    limitTimer = setTimeout(saveLimitNow, 250)
  })
  document.querySelectorAll<HTMLButtonElement>('#attachment-limit-presets .preset-pill').forEach((btn) => {
    btn.addEventListener('click', () => {
      const val = Number(btn.dataset.limitMb)
      if (Number.isFinite(val) && val >= 0) {
        $<HTMLInputElement>('set-max-attachment-mb').value = String(val)
        void persistSettings({ maxAttachmentSizeMb: val })
      }
    })
  })

  $('btn-inject-pack').addEventListener('click', () => void handleWorkbenchExport(false))
  $('btn-copy-md').addEventListener('click', () => void handleCopyMergedMarkdown())
  $('btn-copy-xml').addEventListener('click', () => void handleCopyXml())
  $('btn-download-pack').addEventListener('click', () => void handleWorkbenchExport(true))

  // Tab 2: Settings
  $('set-upload-mode').addEventListener('change', (e) => {
    void persistSettings({ uploadMode: (e.target as HTMLSelectElement).value as UploadMode })
  })
  $('set-auto-long').addEventListener('change', (e) => {
    const el = e.target as HTMLInputElement
    el.setAttribute('aria-checked', el.checked ? 'true' : 'false')
    void persistSettings({ autoInterceptLongText: el.checked })
  })
  let thresholdTimer: ReturnType<typeof setTimeout> | null = null
  const saveThresholdNow = () => {
    if (thresholdTimer !== null) {
      clearTimeout(thresholdTimer)
      thresholdTimer = null
    }
    const val = Number($<HTMLInputElement>('set-threshold').value)
    if (Number.isFinite(val) && val >= 200) {
      void persistSettings({ longTextThreshold: val })
    }
  }
  $('set-threshold').addEventListener('change', saveThresholdNow)
  $('set-threshold').addEventListener('input', () => {
    if (thresholdTimer !== null) clearTimeout(thresholdTimer)
    thresholdTimer = setTimeout(saveThresholdNow, 250)
  })
  $('set-auto-bc').addEventListener('change', (e) => {
    const el = e.target as HTMLInputElement
    el.setAttribute('aria-checked', el.checked ? 'true' : 'false')
    void persistSettings({ autoInterceptBlockClip: el.checked })
  })
  $('set-smart-name').addEventListener('change', (e) => {
    const el = e.target as HTMLInputElement
    el.setAttribute('aria-checked', el.checked ? 'true' : 'false')
    void persistSettings({ smartFileName: el.checked })
  })
  $('set-exclude-sensitive').addEventListener('change', (e) => {
    const el = e.target as HTMLInputElement
    el.setAttribute('aria-checked', el.checked ? 'true' : 'false')
    void persistSettings({ excludeSensitiveByDefault: el.checked })
  })
  $('set-skip-binary').addEventListener('change', (e) => {
    const el = e.target as HTMLInputElement
    el.setAttribute('aria-checked', el.checked ? 'true' : 'false')
    void persistSettings({ skipBinaryPlaceholders: el.checked })
  })
  $('text-ext-select').addEventListener('change', (e) => {
    void persistSettings({ defaultTextExt: (e.target as HTMLSelectElement).value })
  })
}

async function boot(): Promise<void> {
  if (!isDemoMode) {
    sidepanelWindowId = await getCurrentWindowId()
  }
  bindEvents()
  await syncSettingsToUi()
  if (isDemoMode) {
    updateSiteStatusUi({
      state: 'ready',
      label: '演示模式 · 就绪',
      detail: '演示模式：全媒体工作台就绪，不访问浏览器标签页 API'
    })
    mergeIntoWorkbench(DEMO_ITEMS)
    setStatus('演示模式：全媒体工作台就绪（含代码 + PNG + PDF + 敏感文件）')
  } else {
    renderFileList()
    await syncPendingArchiveFromBackground()
    const initialStatusRevision = siteStatusRevision
    void sendRuntimeMessage<BgActiveTabInfoResponse>({
      type: 'bg:getActiveTabInfo',
      ...(sidepanelWindowId !== undefined ? { windowId: sidepanelWindowId } : {})
    })
      .then((res) => {
        if (sidepanelWindowId === undefined) {
          const discovered = res?.tab?.windowId ?? res?.status?.windowId
          if (typeof discovered === 'number' && discovered >= 0) {
            sidepanelWindowId = discovered
          }
        }
        if (siteStatusRevision === initialStatusRevision && res?.status) {
          updateSiteStatusUi(res.status)
        }
      })
      .catch(() => {
        if (siteStatusRevision === initialStatusRevision) {
          updateSiteStatusUi({
            state: 'idle',
            label: '状态检测暂不可用',
            detail: '无法与扩展后台通信，请重新打开侧边栏或刷新扩展'
          })
        }
      })
    // Gently probe Native Messaging host in background so clip-relay-reader.exe lights up green when registered
    void sendRuntimeMessage<{ ok: boolean; status?: NativeBridgeStatus }>({ type: 'bg:nativeStatus' })
      .then((res) => {
        if (res?.status) libController.applyExternalStatus(res.status)
      })
      .catch(() => {})
  }
  updatePlainTextControls()
}

void boot()
