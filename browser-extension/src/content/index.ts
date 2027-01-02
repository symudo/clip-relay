import { base64ToBytes, probeArchiveEnvelope } from '../../../protocol/ts/archiveEnvelope'
import { estimateBlockClipForChat, mergeParsedFiles, parseBlockClipText } from '../../../protocol/ts/blockclipParser'
import { formatBytes, getMimeType, makeTextFileName, utf8ByteLength } from '../../../protocol/ts/fileNaming'
import { scanTextForSecrets } from '../../../protocol/ts/secretScanner'
import { buildRestoreAttachments, splitPlainTextAttachment } from '../shared/archiveRestore'
import { extApi, sendRuntimeMessage } from '../shared/browserApi'
import type {
  BgOpenSidePanelResponse,
  BgPushArchivePartResponse,
  ContentInjectResponse,
  ContentRequest
} from '../shared/messages'
import {
  buildDeliveryErrorActions,
  buildSecretBlockedActions,
  formatSecretBlockedToastMessage,
  type SecretBlockedPayload,
  SIDE_PANEL_FALLBACK_HINT,
  shouldShowArchiveInjectFallbackToast,
  verifyPlainTextRedaction
} from '../shared/recovery'
import {
  type ExtensionSettings,
  loadSettings,
  loadSiteStrategies,
  type RestoreMode,
  SETTINGS_STORAGE_KEY,
  sanitizeSettings,
  saveSiteStrategy
} from '../shared/settings'
import { resolveSiteAdapter } from './adapters/registry'
import { deliverFilesToPage, isDispatchingSyntheticEvent } from './delivery'
import { LazyOverlay } from './overlay'

declare global {
  interface Window {
    __clipRelayContentLoaded?: boolean
  }
}

function insertPlainTextIntoEditor(editor: HTMLElement | null, text: string): void {
  if (!editor) return
  editor.focus()
  if (editor instanceof HTMLTextAreaElement || editor instanceof HTMLInputElement) {
    const start = editor.selectionStart ?? editor.value.length
    const end = editor.selectionEnd ?? editor.value.length
    editor.value = `${editor.value.slice(0, start)}${text}${editor.value.slice(end)}`
    editor.selectionStart = editor.selectionEnd = start + text.length
    editor.dispatchEvent(new Event('input', { bubbles: true }))
    return
  }
  try {
    document.execCommand('insertText', false, text)
  } catch {
    editor.textContent = `${editor.textContent || ''}${text}`
    editor.dispatchEvent(new Event('input', { bubbles: true }))
  }
}

function removePastedTextFromEditor(editor: HTMLElement | null, pastedText: string): boolean {
  if (!editor || !pastedText) return false
  const normPasted = pastedText.replace(/\r\n/g, '\n')

  if (editor instanceof HTMLTextAreaElement || editor instanceof HTMLInputElement) {
    const val = editor.value
    let idx = val.lastIndexOf(pastedText)
    let len = pastedText.length
    if (idx < 0 && normPasted !== pastedText) {
      idx = val.lastIndexOf(normPasted)
      len = normPasted.length
    }
    if (idx >= 0) {
      editor.value = `${val.slice(0, idx)}${val.slice(idx + len)}`
      editor.selectionStart = editor.selectionEnd = idx
      editor.dispatchEvent(new Event('input', { bubbles: true }))
      return true
    }
    return false
  }

  const currentNorm = (editor.innerText || editor.textContent || '').replace(/\r\n/g, '\n').trim()
  if (!currentNorm) return false
  editor.focus()

  if (currentNorm === normPasted.trim()) {
    try {
      const sel = window.getSelection()
      if (sel) {
        const range = document.createRange()
        range.selectNodeContents(editor)
        sel.removeAllRanges()
        sel.addRange(range)
        if (document.execCommand('delete')) {
          editor.dispatchEvent(new Event('input', { bubbles: true }))
          return true
        }
      }
    } catch {}
    editor.textContent = ''
    editor.dispatchEvent(new Event('input', { bubbles: true }))
    return true
  }

  try {
    const beforeLen = currentNorm.length
    if (beforeLen >= normPasted.trim().length && document.execCommand('undo')) {
      const afterNorm = (editor.innerText || editor.textContent || '').replace(/\r\n/g, '\n').trim()
      if (afterNorm.length < beforeLen) {
        editor.dispatchEvent(new Event('input', { bubbles: true }))
        return true
      }
    }
  } catch {}
  return false
}

const TIMED_ACTION_TOAST_DURATION_MS = 10_000

export function initContentScript(): void {
  if (window.__clipRelayContentLoaded) return
  window.__clipRelayContentLoaded = true

  const adapter = resolveSiteAdapter(location.hostname)
  const overlay = new LazyOverlay()
  let busy = false
  let decodingArchive = false
  let pendingFailedDelivery: { files: File[]; label: string } | null = null
  let failedDeliverySeq = 0
  let activePasteUndoAction: (() => void) | null = null
  let pendingSecretBlocked: (SecretBlockedPayload & { id: number }) | null = null
  let secretBlockedSeq = 0

  function takePendingSecretBlocked(): SecretBlockedPayload | null {
    const current = pendingSecretBlocked
    pendingSecretBlocked = null
    if (!current) return null
    return {
      text: current.text,
      customName: current.customName,
      matchCount: current.matchCount
    }
  }

  function clearPendingSecretBlocked(): void {
    pendingSecretBlocked = null
  }

  function makeClearPendingSecretBlocked(blockId: number): () => void {
    return () => {
      if (pendingSecretBlocked?.id === blockId) {
        pendingSecretBlocked = null
      }
    }
  }

  async function requestOpenSidePanel(): Promise<void> {
    try {
      const res = await sendRuntimeMessage<BgOpenSidePanelResponse>({ type: 'bg:openSidePanel' })
      if (!res?.ok) {
        overlay.showToast(SIDE_PANEL_FALLBACK_HINT, 'info', 4500)
      }
    } catch {
      overlay.showToast(SIDE_PANEL_FALLBACK_HINT, 'info', 4500)
    }
  }

  interface PendingChunkedTransfer {
    updatedAt: number
    fileCount: number
    sourceLabel: string
    files: Map<number, { fileName: string; mimeType: string; totalChunks: number; chunks: Map<number, Uint8Array> }>
  }
  const chunkTransfers = new Map<string, PendingChunkedTransfer>()

  function pruneExpiredTransfers(): void {
    const now = Date.now()
    for (const [id, tx] of chunkTransfers) {
      if (now - tx.updatedAt > 120_000) chunkTransfers.delete(id)
    }
  }

  function getActiveExtApi(): any {
    return (globalThis as any).browser ?? (globalThis as any).chrome ?? extApi
  }

  function isExtensionContextAlive(): boolean {
    try {
      return Boolean(getActiveExtApi()?.runtime?.id)
    } catch {
      return false
    }
  }

  let latestSettings: ExtensionSettings | null = null

  function applySettingsSnapshot(s: ExtensionSettings): void {
    latestSettings = s
    cachedSettings = {
      autoInterceptLongText: s.autoInterceptLongText,
      autoInterceptBlockClip: s.autoInterceptBlockClip,
      persistentActionToasts: s.persistentActionToasts,
      longTextThreshold: s.longTextThreshold,
      restoreMode: s.restoreMode
    }
  }

  async function loadFreshSettings(): Promise<ExtensionSettings> {
    // Prefer authoritative storage.local read; fall back to background service worker if needed
    try {
      const s = await loadSettings()
      applySettingsSnapshot(s)
      return s
    } catch {}
    try {
      const res = await sendRuntimeMessage<{ ok?: boolean; settings?: ExtensionSettings }>({ type: 'bg:getSettings' })
      if (res?.settings) {
        const clean = sanitizeSettings(res.settings)
        applySettingsSnapshot(clean)
        return clean
      }
    } catch {}
    return latestSettings ?? sanitizeSettings(cachedSettings)
  }

  async function rememberStrategy(strategy: 'paste' | 'input' | 'drop'): Promise<void> {
    try {
      // Isolated storage key so per-site channel memory can NEVER overwrite user restoreMode!
      await saveSiteStrategy(adapter.id, strategy)
    } catch {}
  }

  async function deliverFilesWithFeedback(files: File[], label: string): Promise<ContentInjectResponse> {
    if (busy) {
      overlay.showToast('正在处理上一批附件，请稍候…', 'info', 1800)
      return { ok: false, error: 'Busy' }
    }
    pendingFailedDelivery = null
    busy = true
    try {
      const [settings, siteStrategies] = await Promise.all([
        loadFreshSettings(),
        loadSiteStrategies().catch(() => ({}))
      ])
      const preferred = (siteStrategies as Record<string, 'paste' | 'input' | 'drop'>)[adapter.id]
      const res = await deliverFilesToPage({
        adapter,
        files,
        uploadMode: settings.uploadMode,
        preferredChannel: preferred
      })
      if (res.ok) {
        if (res.strategy) void rememberStrategy(res.strategy)
        const totalSize = files.reduce((sum, f) => sum + f.size, 0)
        const injectedCount = res.injectedCount ?? files.length
        const failedCount = res.failedCount ?? Math.max(0, files.length - injectedCount)
        const desc =
          files.length === 1
            ? files[0].name
            : failedCount > 0
              ? `成功 ${injectedCount} / 共 ${files.length} 个附件`
              : `${injectedCount} 个附件`
        overlay.showToast(
          `${failedCount > 0 ? '⚠️' : '✅'} ${label}: ${desc} (${formatBytes(totalSize)})`,
          failedCount > 0 ? 'info' : 'success',
          failedCount > 0 ? 4000 : 3000
        )
        return {
          ok: true,
          siteId: adapter.id,
          strategy: res.strategy,
          injectedCount,
          failedCount,
          ...(failedCount > 0 && res.error ? { error: res.error } : {})
        }
      }
      pendingFailedDelivery = { files, label }
      failedDeliverySeq++
      const actions = buildDeliveryErrorActions({
        isBusy: () => busy,
        takeFailedPayload: () => {
          const current = pendingFailedDelivery
          pendingFailedDelivery = null
          return current
        },
        onRetry: (retryFiles, retryLabel) => {
          void deliverFilesWithFeedback(retryFiles, retryLabel)
        },
        files
      })
      overlay.showToast(`⚠️ ${res.error || '未能挂载附件'}`, 'error', 0, actions, () => {
        pendingFailedDelivery = null
      })
      return { ok: false, siteId: adapter.id, error: res.error }
    } finally {
      busy = false
    }
  }

  async function decodeAndDeliverArchiveText(rawText: string, modeOverride?: RestoreMode): Promise<boolean> {
    if (decodingArchive || busy) {
      overlay.showToast('正在解码或挂载上一批附件，请稍候再粘贴…', 'info', 2200)
      return false
    }
    decodingArchive = true
    const failedDeliverySeqBefore = failedDeliverySeq
    try {
      const settings = await loadFreshSettings()
      const mode = modeOverride ?? settings.restoreMode
      const res = await sendRuntimeMessage<BgPushArchivePartResponse>({
        type: 'bg:pushArchivePart',
        rawText,
        intent: 'quick_inject',
        restoreMode: mode
      })
      if (!res?.ok) {
        overlay.showToast(`❌ 归档解码失败: ${res?.error || '未知错误'}`, 'error', 4000)
        return false
      }
      if (!res.complete) {
        const progress = res.progress
        if (progress) {
          overlay.showToast(
            `📦 已接收归档分片 ${progress.receivedParts.length}/${progress.total} (${progress.name})，请继续粘贴下一片或在侧边栏继续`,
            'info',
            4200
          )
        }
        return true
      }
      if (res.injectResult && !res.injectResult.ok) {
        const hasActiveFailedDelivery = pendingFailedDelivery !== null && failedDeliverySeq !== failedDeliverySeqBefore
        if (shouldShowArchiveInjectFallbackToast(res.injectResult, hasActiveFailedDelivery)) {
          overlay.showToast(`⚠️ ${res.injectResult.error || '未能挂载附件'}`, 'error', 3600)
        }
        return false
      }
      return Boolean(res.injectResult?.ok ?? true)
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err)
      overlay.showToast(`❌ 归档解码失败: ${msg}`, 'error', 4000)
      return false
    } finally {
      decodingArchive = false
    }
  }

  async function packBlockClipTextAndDeliver(
    rawText: string,
    mode?: RestoreMode,
    editorToClean: HTMLElement | null = null
  ): Promise<boolean> {
    const settings = await loadFreshSettings()
    const resolvedMode = mode ?? settings.restoreMode
    const parsed = parseBlockClipText(rawText)
    let merged = mergeParsedFiles(parsed)
    if (settings.skipBinaryPlaceholders) merged = merged.filter((m) => !m.isBinary)
    if (settings.excludeSensitiveByDefault) merged = merged.filter((m) => !m.isSensitive)
    if (merged.length === 0) {
      overlay.showToast('未解析到可打包的有效代码文件', 'error', 2600)
      return false
    }

    const extracted = merged.map((m) => ({
      relativePath: m.relativePath,
      bytes: new TextEncoder().encode(m.content),
      isBinary: m.isBinary,
      isMedia: m.isBinary,
      isSensitive: m.isSensitive,
      mimeType: 'text/plain',
      language: m.language,
      textContent: m.content
    }))
    const maxAttachmentBytes = settings.maxAttachmentSizeMb > 0 ? settings.maxAttachmentSizeMb * 1024 * 1024 : 0
    const restored = await buildRestoreAttachments(extracted, resolvedMode, '', undefined, undefined, {
      maxAttachmentBytes
    })
    const files = restored.attachments.map((att) => {
      const buf = att.bytes.buffer.slice(
        att.bytes.byteOffset,
        att.bytes.byteOffset + att.bytes.byteLength
      ) as ArrayBuffer
      return new File([buf], att.fileName, { type: att.mimeType })
    })

    const removed = editorToClean ? removePastedTextFromEditor(editorToClean, rawText) : false
    const res = await deliverFilesWithFeedback(files, restored.summary)
    if (!res.ok && editorToClean && removed) insertPlainTextIntoEditor(editorToClean, rawText)
    return res.ok
  }

  async function deliverPlainTextAttachments(
    text: string,
    customName: string,
    settings: ExtensionSettings,
    redactedSecretCount?: number
  ): Promise<boolean> {
    const { fileName } = makeTextFileName(text, customName, settings.defaultTextExt, settings.smartFileName)
    const maxAttachmentBytes = settings.maxAttachmentSizeMb > 0 ? settings.maxAttachmentSizeMb * 1024 * 1024 : 0
    const attachments = splitPlainTextAttachment(text, fileName, maxAttachmentBytes)
    const files = attachments.map((att) => {
      const buf = att.bytes.buffer.slice(
        att.bytes.byteOffset,
        att.bytes.byteOffset + att.bytes.byteLength
      ) as ArrayBuffer
      return new File([buf], att.fileName, { type: att.mimeType })
    })
    const label =
      typeof redactedSecretCount === 'number'
        ? files.length > 1
          ? `已脱敏 ${redactedSecretCount} 处敏感密钥并附加`
          : `已脱敏 ${redactedSecretCount} 处敏感密钥并附加 1 个附件`
        : files.length > 1
          ? `已按 ≤${settings.maxAttachmentSizeMb} MB 拆分为 ${files.length} 个文本附件`
          : '已转为文件附件'
    const res = await deliverFilesWithFeedback(files, label)
    return res.ok
  }

  async function deliverRedactedPlainText(payload: SecretBlockedPayload): Promise<boolean> {
    const settings = await loadFreshSettings()
    const verified = verifyPlainTextRedaction(payload.text)
    if (!verified.ok) {
      overlay.showToast(verified.errorMessage, 'error', 4500)
      return false
    }
    return deliverPlainTextAttachments(verified.redactedText, payload.customName, settings, verified.matchCount)
  }

  async function deliverPlainTextAsFile(text: string, customName = ''): Promise<boolean> {
    const settings = await loadFreshSettings()
    if (settings.excludeSensitiveByDefault) {
      const scan = scanTextForSecrets(text)
      if (scan.matchCount > 0) {
        const blockId = ++secretBlockedSeq
        pendingSecretBlocked = {
          id: blockId,
          text,
          customName,
          matchCount: scan.matchCount
        }
        const actions = buildSecretBlockedActions({
          isBusy: () => busy,
          takePendingSecret: takePendingSecretBlocked,
          clearPendingSecret: clearPendingSecretBlocked,
          onRedactAndAttach: (payload) => {
            void deliverRedactedPlainText(payload)
          },
          onOpenSidePanel: () => {
            void requestOpenSidePanel()
          }
        })
        overlay.showToast(
          formatSecretBlockedToastMessage(scan.matchCount, scan.rules),
          'error',
          0,
          actions,
          makeClearPendingSecretBlocked(blockId)
        )
        return false
      }
    }
    return deliverPlainTextAttachments(text, customName, settings)
  }

  // Cached copy of settings for synchronous paste decisions
  let cachedSettings = {
    autoInterceptLongText: true,
    autoInterceptBlockClip: false,
    persistentActionToasts: false,
    longTextThreshold: 4000,
    restoreMode: 'zip' as RestoreMode
  }

  function showPasteUndoToast(message: string, editor: HTMLElement, originalText: string, persistent: boolean): void {
    const triggerUndo = () => {
      activePasteUndoAction = null
      if (!editor.isConnected) {
        overlay.showToast('原输入框已失效或页面已切换，无法改贴原文', 'info', 3500)
        return
      }
      insertPlainTextIntoEditor(editor, originalText)
    }
    const durationMs = persistent ? 0 : TIMED_ACTION_TOAST_DURATION_MS
    overlay.showToast(
      message,
      'success',
      durationMs,
      {
        label: '改贴原文',
        title: '改贴原文 (Alt+Shift+U)',
        ariaKeyShortcuts: 'Alt+Shift+U',
        onClick: triggerUndo
      },
      () => {
        if (activePasteUndoAction === triggerUndo) {
          activePasteUndoAction = null
        }
      }
    )
    activePasteUndoAction = triggerUndo
  }

  void loadFreshSettings()

  getActiveExtApi()?.storage?.onChanged?.addListener?.((changes: Record<string, any>, areaName?: string) => {
    if (areaName && areaName !== 'local') return
    const next = changes?.[SETTINGS_STORAGE_KEY]?.newValue
    if (next) {
      applySettingsSnapshot(sanitizeSettings(next))
    }
  })

  // Zero-persistent-DOM smart paste capture listener (auto-detaches if extension was reloaded)
  const onPaste = (e: ClipboardEvent) => {
    if (!isExtensionContextAlive()) {
      window.removeEventListener('paste', onPaste, true)
      return
    }
    if (!e.isTrusted) return
    if (isDispatchingSyntheticEvent()) return
    const cd = e.clipboardData
    if (!cd) return

    const hasNativeFile = Array.from(cd.items || []).some((it) => it.kind === 'file')
    const text = cd.getData('text/plain') || ''
    if (!text) return
    if (hasNativeFile && text.length < 400) return

    const editor = adapter.findEditor(document)
    if (!editor) return
    const target = e.target as Node | null
    const active = document.activeElement
    const inEditor =
      target === editor ||
      active === editor ||
      (active && editor.contains(active)) ||
      (target && editor.contains(target))
    if (!inEditor) return

    // 1. CR-ARCHIVE-V1 envelope -> ALWAYS intercept even while busy so Base64 never floods the chat input!
    const archiveProbe = probeArchiveEnvelope(text)
    if (archiveProbe.match) {
      e.preventDefault()
      e.stopPropagation()
      e.stopImmediatePropagation()
      if (busy || decodingArchive) {
        overlay.showToast('正在处理上一批附件，请稍候再粘贴下一片…', 'info', 2200)
        return
      }
      // Do not pass cachedSettings.restoreMode here so decodeAndDeliverArchiveText uses fresh loadSettings()
      void decodeAndDeliverArchiveText(text)
      return
    }

    if (busy || decodingArchive) return

    // 2. Classic BlockClip multi-file markdown
    const bcProbe = estimateBlockClipForChat(text)
    if (bcProbe.match) {
      if (cachedSettings.autoInterceptBlockClip) {
        e.preventDefault()
        e.stopPropagation()
        e.stopImmediatePropagation()
        // Let packBlockClipTextAndDeliver read fresh storage.local settings (never rely on stale cache)
        void loadFreshSettings().then(async (fresh) => {
          const ok = await packBlockClipTextAndDeliver(text, fresh.restoreMode)
          if (!ok) return
          showPasteUndoToast(
            `已自动转为${fresh.restoreMode === 'hybrid_md' ? '单文件 MD' : '完整 ZIP'}附件`,
            editor,
            text,
            fresh.persistentActionToasts
          )
        })
      } else {
        const zipBtn = {
          label: '📦 打包 ZIP',
          primary: cachedSettings.restoreMode !== 'hybrid_md',
          onClick: () => void packBlockClipTextAndDeliver(text, 'zip', editor)
        }
        const mdBtn = {
          label: '📄 单文件 MD',
          primary: cachedSettings.restoreMode === 'hybrid_md',
          onClick: () => void packBlockClipTextAndDeliver(text, 'hybrid_md', editor)
        }
        overlay.showActionPill(
          `检测到 BlockClip 代码 (${bcProbe.estimatedFiles} 个文件 · ${formatBytes(utf8ByteLength(text))})`,
          cachedSettings.restoreMode === 'hybrid_md' ? [mdBtn, zipBtn] : [zipBtn, mdBtn]
        )
      }
      return
    }

    // 3. Long plain text -> auto convert to text file
    if (cachedSettings.autoInterceptLongText && text.length >= cachedSettings.longTextThreshold) {
      e.preventDefault()
      e.stopPropagation()
      e.stopImmediatePropagation()
      void deliverPlainTextAsFile(text).then((ok) => {
        if (!ok) return
        const persistent = latestSettings?.persistentActionToasts ?? cachedSettings.persistentActionToasts
        showPasteUndoToast(`已将 ${text.length.toLocaleString()} 字长文本转为附件`, editor, text, persistent)
      })
    }
  }
  window.addEventListener('paste', onPaste, true)

  const onKeyDown = (e: KeyboardEvent) => {
    if (!isExtensionContextAlive()) {
      document.removeEventListener('keydown', onKeyDown)
      return
    }
    if (!activePasteUndoAction) return
    if (e.altKey && e.shiftKey && !e.ctrlKey && !e.metaKey && (e.key === 'u' || e.key === 'U' || e.code === 'KeyU')) {
      e.preventDefault()
      e.stopPropagation()
      const undo = activePasteUndoAction
      activePasteUndoAction = null
      overlay.hideToast(false)
      undo()
    }
  }
  document.addEventListener?.('keydown', onKeyDown)

  // Handle commands from Background / Side Panel
  const useFirefoxPromise = typeof (globalThis as any).browser !== 'undefined'
  const api = getActiveExtApi()
  api?.runtime?.onMessage?.addListener?.((msg: ContentRequest, _sender: any, sendResponse: (resp: any) => void) => {
    if (!msg || typeof msg.type !== 'string' || !msg.type.startsWith('cs:')) return false

    if (msg.type === 'cs:ping') {
      const pong = { ok: true, siteId: adapter.id, displayName: adapter.displayName }
      if (useFirefoxPromise) return Promise.resolve(pong)
      sendResponse(pong)
      return false
    }

    if (msg.type === 'cs:settingsUpdated') {
      applySettingsSnapshot(sanitizeSettings(msg.settings))
      const ack = { ok: true }
      if (useFirefoxPromise) return Promise.resolve(ack)
      sendResponse(ack)
      return false
    }

    if (msg.type === 'cs:injectFiles') {
      const promise = (async (): Promise<ContentInjectResponse> => {
        try {
          const files = msg.files.map((item) => {
            const bytes = base64ToBytes(item.dataBase64)
            const buf = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
            return new File([buf], item.fileName, { type: item.mimeType || getMimeType(item.fileName) })
          })
          const label = msg.sourceLabel ? `${msg.sourceLabel} 已注入` : '已注入附件'
          return await deliverFilesWithFeedback(files, label)
        } catch (err) {
          return { ok: false, siteId: adapter.id, error: err instanceof Error ? err.message : String(err) }
        }
      })()
      if (useFirefoxPromise) return promise
      void promise.then(sendResponse, (err) => {
        sendResponse({ ok: false, siteId: adapter.id, error: err instanceof Error ? err.message : String(err) })
      })
      return true
    }

    if (msg.type === 'cs:injectFileChunk') {
      const promise = (async (): Promise<ContentInjectResponse> => {
        try {
          pruneExpiredTransfers()
          let tx = chunkTransfers.get(msg.transferId)
          if (!tx) {
            tx = {
              updatedAt: Date.now(),
              fileCount: msg.fileCount,
              sourceLabel: msg.sourceLabel || 'ClipRelay',
              files: new Map()
            }
            chunkTransfers.set(msg.transferId, tx)
          }
          tx.updatedAt = Date.now()
          let fileSlot = tx.files.get(msg.fileIndex)
          if (!fileSlot) {
            fileSlot = {
              fileName: msg.fileName,
              mimeType: msg.mimeType || getMimeType(msg.fileName),
              totalChunks: msg.totalChunks,
              chunks: new Map()
            }
            tx.files.set(msg.fileIndex, fileSlot)
          }
          fileSlot.chunks.set(msg.chunkIndex, base64ToBytes(msg.dataBase64))

          // Check whether all files and all chunks in this transfer have arrived
          if (tx.files.size < tx.fileCount) {
            return { ok: true, accepted: true, siteId: adapter.id }
          }
          for (let fi = 0; fi < tx.fileCount; fi++) {
            const slot = tx.files.get(fi)
            if (!slot || slot.chunks.size < slot.totalChunks) {
              return { ok: true, accepted: true, siteId: adapter.id }
            }
          }

          chunkTransfers.delete(msg.transferId)
          const assembledFiles: File[] = []
          for (let fi = 0; fi < tx.fileCount; fi++) {
            const slot = tx.files.get(fi)!
            let totalLen = 0
            for (let ci = 0; ci < slot.totalChunks; ci++) {
              totalLen += slot.chunks.get(ci)!.byteLength
            }
            const merged = new Uint8Array(totalLen)
            let off = 0
            for (let ci = 0; ci < slot.totalChunks; ci++) {
              const part = slot.chunks.get(ci)!
              merged.set(part, off)
              off += part.byteLength
            }
            assembledFiles.push(new File([merged.buffer], slot.fileName, { type: slot.mimeType }))
          }
          const label = tx.sourceLabel ? `${tx.sourceLabel} 已注入` : '已注入附件'
          return await deliverFilesWithFeedback(assembledFiles, label)
        } catch (err) {
          chunkTransfers.delete(msg.transferId)
          return { ok: false, siteId: adapter.id, error: err instanceof Error ? err.message : String(err) }
        }
      })()
      if (useFirefoxPromise) return promise
      void promise.then(sendResponse, (err) => {
        sendResponse({ ok: false, siteId: adapter.id, error: err instanceof Error ? err.message : String(err) })
      })
      return true
    }

    if (msg.type === 'cs:triggerClipboardAsFile') {
      const promise = (async () => {
        try {
          const text = await navigator.clipboard.readText()
          if (!text?.trim()) {
            overlay.showToast('剪贴板为空，未检测到文本', 'info', 2200)
            return { ok: false, error: 'Empty clipboard' }
          }
          if (probeArchiveEnvelope(text).match) {
            const ok = await decodeAndDeliverArchiveText(text, msg.restoreMode)
            return { ok, siteId: adapter.id }
          }
          const isBlockClip = estimateBlockClipForChat(text, 1).match
          const parsed = isBlockClip ? parseBlockClipText(text) : []
          const settings = await loadFreshSettings()
          const ok =
            parsed.length > 0
              ? await packBlockClipTextAndDeliver(text, msg.restoreMode || settings.restoreMode)
              : await deliverPlainTextAsFile(text, msg.customName || '')
          return { ok, siteId: adapter.id }
        } catch (err) {
          const errMsg = err instanceof Error ? err.message : String(err)
          overlay.showToast('请打开 ClipRelay 侧边栏点「⚡ 读剪贴板一键直注」或在输入框直接 Ctrl+V', 'error', 3600)
          return { ok: false, error: errMsg }
        }
      })()
      if (useFirefoxPromise) return promise
      void promise.then(sendResponse, (err) => {
        sendResponse({ ok: false, siteId: adapter.id, error: err instanceof Error ? err.message : String(err) })
      })
      return true
    }

    return false
  })
}

if (typeof window !== 'undefined') {
  initContentScript()
}
