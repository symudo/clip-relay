import { bytesToBase64 } from '../../../protocol/ts/archiveEnvelope'
import { makeTextFileName } from '../../../protocol/ts/fileNaming'
import { scanTextForSecrets } from '../../../protocol/ts/secretScanner'
import {
  type RestoredAttachment,
  restoreZipBytesToAttachments,
  splitPlainTextAttachment
} from '../shared/archiveRestore'
import {
  extApi,
  getExtApi,
  getTabById,
  isFirefoxRuntime,
  queryActiveTab,
  queryAllHttpTabs,
  sendTabMessage
} from '../shared/browserApi'
import {
  type BgActiveTabInfoResponse,
  type BgArchiveInjectResult,
  type BgNativeExportResponse,
  type BgNativeListResponse,
  type BgOpenSidePanelResponse,
  type BgPendingArchiveResponse,
  type BgPushArchivePartResponse,
  type BgReadCompletedArchiveChunkResponse,
  type BgRequest,
  type ContentInjectResponse,
  DIRECT_IPC_MAX_RAW_BYTES,
  IPC_CHUNK_RAW_BYTES,
  type PendingArchiveSummary,
  type SerializedInjectFile,
  type SidepanelEvent
} from '../shared/messages'
import { type ExtensionSettings, loadSettings, type RestoreMode, saveSettings } from '../shared/settings'
import { ArchiveReassemblyStore, IndexedDbReassemblyBackend, MemoryReassemblyBackend } from './archiveReassemblyStore'
import { type NativeExportHeader, NativeReaderBridge } from './nativeBridge'
import { ActiveTabStatusCoordinator, classifyActiveTab, describeRestrictedPage, type TabLike } from './tabStatus'

export interface RuntimeSenderLike {
  id?: string
  url?: string
  origin?: string
  tab?: { id?: number; windowId?: number; url?: string } | null
}

export interface RuntimeIdentityLike {
  id?: string
  getURL?: (path: string) => string
}

const CONTENT_SCRIPT_ALLOWED_BG_TYPES = new Set<BgRequest['type']>([
  'bg:getSettings',
  'bg:pushArchivePart',
  'bg:openSidePanel'
])

function getRuntimeIdentity(): RuntimeIdentityLike | undefined {
  return getExtApi()?.runtime
}

export function isSameExtensionSender(
  sender: RuntimeSenderLike | undefined | null,
  runtime: RuntimeIdentityLike | undefined = getRuntimeIdentity()
): boolean {
  const runtimeId = runtime?.id
  return typeof runtimeId === 'string' && runtimeId.length > 0 && sender?.id === runtimeId
}

export function isPrivilegedExtensionSender(
  sender: RuntimeSenderLike | undefined | null,
  runtime: RuntimeIdentityLike | undefined = getRuntimeIdentity()
): boolean {
  if (!isSameExtensionSender(sender, runtime)) return false
  if (sender?.tab) return false
  const extensionBaseUrl = typeof runtime?.getURL === 'function' ? runtime.getURL('') : ''
  if (typeof extensionBaseUrl !== 'string' || extensionBaseUrl.length === 0) return false
  const normalizedBaseUrl = extensionBaseUrl.endsWith('/') ? extensionBaseUrl : `${extensionBaseUrl}/`
  return typeof sender?.url === 'string' && sender.url.startsWith(normalizedBaseUrl)
}

export function isContentScriptSender(
  sender: RuntimeSenderLike | undefined | null,
  runtime: RuntimeIdentityLike | undefined = getRuntimeIdentity()
): boolean {
  return isSameExtensionSender(sender, runtime) && Boolean(sender?.tab)
}

const archiveStore = new ArchiveReassemblyStore(
  typeof indexedDB !== 'undefined' ? new IndexedDbReassemblyBackend() : new MemoryReassemblyBackend()
)

interface CompletedArchiveBuffer {
  bytes: Uint8Array
  createdAt: number
}

const COMPLETED_BUFFER_TTL_MS = 60_000
const completedWorkbenchBuffers = new Map<string, CompletedArchiveBuffer>()

function pruneCompletedWorkbenchBuffers(now = Date.now()): void {
  for (const [token, entry] of completedWorkbenchBuffers) {
    if (now - entry.createdAt >= COMPLETED_BUFFER_TTL_MS) {
      completedWorkbenchBuffers.delete(token)
    }
  }
}

function attachZipPayloadToResponse(
  zipBytes: Uint8Array,
  tokenPrefix: string
): { zipBase64?: string; downloadToken?: string; totalChunks?: number; totalBytes: number } {
  const totalBytes = zipBytes.byteLength
  if (totalBytes <= DIRECT_IPC_MAX_RAW_BYTES) {
    return {
      zipBase64: bytesToBase64(zipBytes),
      totalBytes
    }
  }

  pruneCompletedWorkbenchBuffers()
  const downloadToken = `${tokenPrefix}_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`
  completedWorkbenchBuffers.set(downloadToken, { bytes: zipBytes, createdAt: Date.now() })
  const totalChunks = Math.max(1, Math.ceil(totalBytes / IPC_CHUNK_RAW_BYTES))
  return {
    downloadToken,
    totalChunks,
    totalBytes
  }
}

function broadcastSidepanelEvent(event: SidepanelEvent): void {
  try {
    const api = getExtApi()
    if (isFirefoxRuntime()) {
      Promise.resolve(api?.runtime?.sendMessage?.(event)).catch(() => {})
      return
    }
    api?.runtime?.sendMessage?.(event, () => {
      void api?.runtime?.lastError
    })
  } catch {}
}

function broadcastPendingArchive(pending: PendingArchiveSummary | null): void {
  broadcastSidepanelEvent({ type: 'sp:pendingArchiveUpdated', pending })
}

async function restoreNativePayloadAndInject(
  header: NativeExportHeader,
  bytes: Uint8Array,
  options: { restoreMode?: RestoreMode; tabId?: number } = {}
): Promise<BgArchiveInjectResult> {
  const settings = await loadSettings()
  const maxAttachmentBytes = settings.maxAttachmentSizeMb > 0 ? settings.maxAttachmentSizeMb * 1024 * 1024 : 0
  const target = await resolveQuickInjectTargetTab(options.tabId)

  if (header.isPlainText) {
    const text = new TextDecoder().decode(bytes)
    if (settings.excludeSensitiveByDefault) {
      const scan = scanTextForSecrets(text)
      if (scan.matchCount > 0) {
        const rulesLabel = scan.rules.slice(0, 3).join(', ')
        return {
          ok: false,
          blockedBySecretScan: true,
          error: `检测到纯文本包含 ${scan.matchCount} 处敏感密钥（${rulesLabel}），已拦截自动注入；请先在阅读器或工作台点击「一键脱敏」后再发送`
        }
      }
    }
    const { fileName } = makeTextFileName(
      text,
      header.archiveName || '',
      settings.defaultTextExt,
      settings.smartFileName
    )
    const attachments = splitPlainTextAttachment(text, fileName, maxAttachmentBytes)
    const totalBytes = attachments.reduce((sum, a) => sum + a.bytes.byteLength, 0)
    const delivered = await deliverAttachmentsToTab(
      target.id,
      attachments,
      attachments.length > 1 ? `Reader (${attachments.length} parts)` : 'Reader',
      target.url
    )
    return {
      ok: delivered.ok,
      siteId: delivered.siteId,
      strategy: delivered.strategy,
      injectedCount: delivered.injectedCount ?? attachments.length,
      failedCount: delivered.failedCount,
      summary: attachments.length > 1 ? `${fileName} (${attachments.length} 份拆分)` : fileName,
      totalBytes,
      attachmentCount: attachments.length,
      error: delivered.error
    }
  }

  const mode: RestoreMode =
    options.restoreMode ??
    (header.restoreMode === 'zip' || header.restoreMode === 'hybrid_md' ? header.restoreMode : settings.restoreMode)
  const restored = await restoreZipBytesToAttachments(
    bytes,
    header.archiveName || 'relay.zip',
    mode,
    settings.excludeSensitiveByDefault,
    '',
    { maxAttachmentBytes, preScanned: true }
  )
  const totalBytes = restored.attachments.reduce((sum, a) => sum + a.bytes.byteLength, 0)
  const delivered = await deliverAttachmentsToTab(target.id, restored.attachments, restored.summary, target.url)
  return {
    ok: delivered.ok,
    siteId: delivered.siteId,
    strategy: delivered.strategy,
    injectedCount: delivered.injectedCount ?? restored.attachments.length,
    failedCount: delivered.failedCount,
    summary: restored.summary,
    totalBytes,
    attachmentCount: restored.attachments.length,
    error: delivered.error
  }
}

const nativeBridge = new NativeReaderBridge({
  onDbChanged: (dbPath, revision) => {
    broadcastSidepanelEvent({ type: 'sp:nativeDbChanged', dbPath, revision })
  },
  onPushPayload: async (header, bytes) => {
    try {
      const injectResult = await restoreNativePayloadAndInject(header, bytes)
      const summary = injectResult.ok
        ? `已注入 ${injectResult.injectedCount ?? injectResult.attachmentCount ?? 1} 个附件到当前 AI 对话 (${injectResult.summary || header.archiveName})`
        : `注入失败：${injectResult.error || '当前标签页未接收附件'}`
      broadcastSidepanelEvent({ type: 'sp:nativePushResult', ok: injectResult.ok, summary })
      return { ok: injectResult.ok, summary }
    } catch (err) {
      const summary = `注入失败：${err instanceof Error ? err.message : String(err)}`
      broadcastSidepanelEvent({ type: 'sp:nativePushResult', ok: false, summary })
      return { ok: false, summary }
    }
  },
  onPushError: (_transferId, error) => {
    const summary = `推送失败：${error}`
    broadcastSidepanelEvent({ type: 'sp:nativePushResult', ok: false, summary })
  }
})

async function ensureContentScriptOnTab(tabId: number, tabUrl?: string): Promise<void> {
  try {
    const pong = await sendTabMessage<{ ok?: boolean }>(tabId, { type: 'cs:ping' })
    if (pong?.ok) return
  } catch {
    // Dynamically inject when page predates extension reload or is a generic AI site
  }

  const url = tabUrl ?? (await getTabById(tabId))?.url
  const restricted = describeRestrictedPage(url)
  if (restricted) {
    throw new Error(restricted)
  }

  const scriptingApi = getExtApi()?.scripting
  if (!scriptingApi?.executeScript) {
    throw new Error('当前浏览器环境不支持动态注入脚本，请刷新目标 AI 网页后重试')
  }

  try {
    await scriptingApi.executeScript({
      target: { tabId },
      files: ['content.js']
    })
  } catch (err) {
    const raw = err instanceof Error ? err.message : String(err)
    if (/cannot access|missing host permission|permission/i.test(raw)) {
      throw new Error(`无法访问当前页面（请在浏览器扩展详情页授予站点访问权限，或刷新网页后重试）。原始信息：${raw}`)
    }
    throw new Error(`无法注入页面脚本：${raw}`)
  }

  for (let attempt = 0; attempt < 4; attempt++) {
    try {
      const pong = await sendTabMessage<{ ok?: boolean }>(tabId, { type: 'cs:ping' })
      if (pong?.ok) return
    } catch {
      await new Promise((r) => setTimeout(r, 50))
    }
  }
}

async function resolveTargetTab(explicitTabId?: number): Promise<{ id: number; url?: string }> {
  if (typeof explicitTabId === 'number' && explicitTabId >= 0) {
    const tab = await getTabById(explicitTabId)
    return { id: explicitTabId, url: tab?.url }
  }
  const tab = await queryActiveTab()
  if (tab && typeof tab.id === 'number') return { id: tab.id, url: tab.url }
  throw new Error('未找到当前活动标签页，请先点击选中 AI 对话标签页')
}

async function broadcastSettingsToTabs(settings: ExtensionSettings): Promise<void> {
  const tabs = await queryAllHttpTabs()
  await Promise.allSettled(
    tabs
      .filter((t) => typeof t.id === 'number')
      .map((t) => sendTabMessage(t.id as number, { type: 'cs:settingsUpdated', settings }))
  )
}

async function injectFilesIntoTab(
  tabId: number,
  files: SerializedInjectFile[],
  sourceLabel = 'ClipRelay',
  tabUrl?: string
): Promise<ContentInjectResponse> {
  await ensureContentScriptOnTab(tabId, tabUrl)
  return sendTabMessage<ContentInjectResponse>(tabId, {
    type: 'cs:injectFiles',
    files,
    sourceLabel
  })
}

async function deliverAttachmentsToTab(
  tabId: number,
  attachments: RestoredAttachment[],
  sourceLabel = 'ClipRelay',
  tabUrl?: string
): Promise<ContentInjectResponse> {
  const totalBytes = attachments.reduce((sum, att) => sum + att.bytes.byteLength, 0)
  if (totalBytes <= DIRECT_IPC_MAX_RAW_BYTES) {
    return injectFilesIntoTab(
      tabId,
      attachments.map((att) => ({
        fileName: att.fileName,
        mimeType: att.mimeType,
        dataBase64: bytesToBase64(att.bytes)
      })),
      sourceLabel,
      tabUrl
    )
  }

  await ensureContentScriptOnTab(tabId, tabUrl)
  const transferId = `bg_tx_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`
  let lastRes: ContentInjectResponse = { ok: false, error: '分片注入未完成' }
  for (let fileIndex = 0; fileIndex < attachments.length; fileIndex++) {
    const att = attachments[fileIndex]
    const totalChunks = Math.max(1, Math.ceil(att.bytes.byteLength / IPC_CHUNK_RAW_BYTES))
    for (let chunkIndex = 0; chunkIndex < totalChunks; chunkIndex++) {
      const start = chunkIndex * IPC_CHUNK_RAW_BYTES
      const slice = att.bytes.subarray(start, Math.min(att.bytes.byteLength, start + IPC_CHUNK_RAW_BYTES))
      lastRes = await sendTabMessage<ContentInjectResponse>(tabId, {
        type: 'cs:injectFileChunk',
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
      if (!lastRes?.ok) return lastRes
    }
  }
  return lastRes
}

async function resolveQuickInjectTargetTab(
  explicitTabId?: number,
  fallbackTabId?: number
): Promise<{ id: number; url?: string }> {
  if (typeof explicitTabId === 'number' && explicitTabId >= 0) {
    const tab = await getTabById(explicitTabId)
    return { id: explicitTabId, url: tab?.url }
  }
  const active = await queryActiveTab()
  if (active && typeof active.id === 'number') {
    return { id: active.id, url: active.url }
  }
  if (typeof fallbackTabId === 'number' && fallbackTabId >= 0) {
    const tab = await getTabById(fallbackTabId)
    if (tab && typeof tab.id === 'number') {
      return { id: tab.id, url: tab.url }
    }
  }
  throw new Error('未找到当前活动标签页，请先点击选中 AI 对话标签页')
}

export async function handleBgRequest(msg: BgRequest, sender?: RuntimeSenderLike): Promise<any> {
  if (!isSameExtensionSender(sender)) {
    return { ok: false, error: 'Unauthorized sender' }
  }

  const privileged = isPrivilegedExtensionSender(sender)
  if (!privileged) {
    if (!isContentScriptSender(sender)) {
      return { ok: false, error: 'Unauthorized sender' }
    }
    if (!CONTENT_SCRIPT_ALLOWED_BG_TYPES.has(msg.type)) {
      return { ok: false, error: 'Privileged extension origin required' }
    }
  }

  switch (msg.type) {
    case 'bg:injectFiles': {
      try {
        const target = await resolveTargetTab(msg.tabId)
        const res = await injectFilesIntoTab(target.id, msg.files, msg.sourceLabel || 'ClipRelay', target.url)
        return {
          ok: res.ok,
          injectedCount: res.injectedCount ?? msg.files.length,
          failedCount: res.failedCount,
          strategy: res.strategy,
          siteId: res.siteId,
          error: res.error
        }
      } catch (err) {
        return { ok: false, error: err instanceof Error ? err.message : String(err) }
      }
    }

    case 'bg:injectFileChunk': {
      try {
        const target = await resolveTargetTab(msg.tabId)
        await ensureContentScriptOnTab(target.id, target.url)
        const { tabId: _tabId, type: _type, ...chunkPayload } = msg
        return await sendTabMessage<ContentInjectResponse>(target.id, {
          type: 'cs:injectFileChunk',
          ...chunkPayload
        })
      } catch (err) {
        return { ok: false, error: err instanceof Error ? err.message : String(err) }
      }
    }

    case 'bg:injectTextAsFile': {
      try {
        const target = await resolveTargetTab(msg.tabId)
        const settings = await loadSettings()
        const { fileName } = makeTextFileName(
          msg.text,
          msg.fileName || '',
          msg.ext || settings.defaultTextExt,
          settings.smartFileName
        )
        const maxAttachmentBytes = settings.maxAttachmentSizeMb > 0 ? settings.maxAttachmentSizeMb * 1024 * 1024 : 0
        const attachments = splitPlainTextAttachment(msg.text, fileName, maxAttachmentBytes)
        const totalBytes = attachments.reduce((sum, a) => sum + a.bytes.byteLength, 0)
        const res = await deliverAttachmentsToTab(
          target.id,
          attachments,
          attachments.length > 1 ? `Text (${attachments.length} parts)` : 'Text',
          target.url
        )
        return {
          ok: res.ok,
          fileName: attachments.length > 1 ? `${fileName} (${attachments.length} 份拆分)` : fileName,
          byteLength: totalBytes,
          injectedCount: res.injectedCount ?? attachments.length,
          strategy: res.strategy,
          siteId: res.siteId,
          error: res.error
        }
      } catch (err) {
        return { ok: false, error: err instanceof Error ? err.message : String(err) }
      }
    }

    case 'bg:pushArchivePart': {
      const senderTabId = typeof sender?.tab?.id === 'number' && sender.tab.id >= 0 ? sender.tab.id : undefined
      if (!privileged && senderTabId === undefined) {
        return { ok: false, error: 'Missing sender tab' }
      }
      const effectiveIntent = privileged ? msg.intent : 'quick_inject'
      const effectiveTabId = privileged ? (msg.tabId ?? senderTabId) : senderTabId
      try {
        const result = await archiveStore.pushText(msg.rawText, {
          intent: effectiveIntent,
          restoreMode: msg.restoreMode,
          customName: msg.customName,
          tabId: effectiveTabId
        })

        if (!result.complete || !result.zipBytes) {
          broadcastPendingArchive(result.summary)
          const partialRes: BgPushArchivePartResponse = {
            ok: true,
            complete: false,
            intent: result.summary.intent,
            progress: result.summary,
            ...(privileged ? { pending: result.summary } : {})
          }
          return partialRes
        }

        const nextPending = await archiveStore.getPending()
        broadcastPendingArchive(nextPending)

        if (!privileged || result.summary.intent === 'quick_inject') {
          try {
            const settings = await loadSettings()
            const mode = result.summary.restoreMode ?? settings.restoreMode
            const customName = result.summary.customName ?? ''
            const maxAttachmentBytes = settings.maxAttachmentSizeMb > 0 ? settings.maxAttachmentSizeMb * 1024 * 1024 : 0
            const restored = await restoreZipBytesToAttachments(
              result.zipBytes,
              result.summary.name,
              mode,
              settings.excludeSensitiveByDefault,
              customName,
              { maxAttachmentBytes }
            )
            const totalBytes = restored.attachments.reduce((sum, a) => sum + a.bytes.byteLength, 0)
            const target = privileged
              ? await resolveQuickInjectTargetTab(effectiveTabId, result.summary.tabId)
              : {
                  id: senderTabId as number,
                  url: (await getTabById(senderTabId as number))?.url ?? sender?.tab?.url
                }
            const delivered = await deliverAttachmentsToTab(
              target.id,
              restored.attachments,
              restored.summary,
              target.url
            )
            const injectResult: BgArchiveInjectResult = {
              ok: delivered.ok,
              siteId: delivered.siteId,
              strategy: delivered.strategy,
              injectedCount: delivered.injectedCount ?? restored.attachments.length,
              failedCount: delivered.failedCount,
              summary: restored.summary,
              totalBytes,
              attachmentCount: restored.attachments.length,
              error: delivered.error
            }
            const quickRes: BgPushArchivePartResponse = {
              ok: true,
              complete: true,
              intent: 'quick_inject',
              progress: result.summary,
              ...(privileged ? { pending: nextPending } : {}),
              ...(privileged && !injectResult.ok ? attachZipPayloadToResponse(result.zipBytes, 'qi') : {}),
              injectResult
            }
            return quickRes
          } catch (err) {
            const injectResult: BgArchiveInjectResult = {
              ok: false,
              error: err instanceof Error ? err.message : String(err)
            }
            const quickErrRes: BgPushArchivePartResponse = {
              ok: true,
              complete: true,
              intent: 'quick_inject',
              progress: result.summary,
              ...(privileged ? { pending: nextPending } : {}),
              ...(privileged ? attachZipPayloadToResponse(result.zipBytes, 'qi') : {}),
              injectResult
            }
            return quickErrRes
          }
        }

        // workbench_load intent: return direct base64 for <=16 MB, or chunked download token for >16 MB
        const wbRes: BgPushArchivePartResponse = {
          ok: true,
          complete: true,
          intent: 'workbench_load',
          progress: result.summary,
          pending: nextPending,
          ...attachZipPayloadToResponse(result.zipBytes, 'wb')
        }
        return wbRes
      } catch (err) {
        const pending = await archiveStore.getPending().catch(() => null)
        broadcastPendingArchive(pending)
        const errRes: BgPushArchivePartResponse = {
          ok: false,
          ...(privileged ? { pending } : {}),
          error: err instanceof Error ? err.message : String(err)
        }
        return errRes
      }
    }

    case 'bg:getPendingArchive': {
      try {
        const pending = await archiveStore.getPending(msg.id)
        const res: BgPendingArchiveResponse = { ok: true, pending }
        return res
      } catch (err) {
        const res: BgPendingArchiveResponse = {
          ok: false,
          pending: null,
          error: err instanceof Error ? err.message : String(err)
        }
        return res
      }
    }

    case 'bg:clearPendingArchive': {
      try {
        await archiveStore.clear(msg.id)
        const pending = await archiveStore.getPending()
        broadcastPendingArchive(pending)
        const res: BgPendingArchiveResponse = { ok: true, pending }
        return res
      } catch (err) {
        const res: BgPendingArchiveResponse = {
          ok: false,
          pending: null,
          error: err instanceof Error ? err.message : String(err)
        }
        return res
      }
    }

    case 'bg:readCompletedArchiveChunk': {
      pruneCompletedWorkbenchBuffers()
      const entry = completedWorkbenchBuffers.get(msg.token)
      if (!entry) {
        const res: BgReadCompletedArchiveChunkResponse = {
          ok: false,
          error: '归档缓存已过期，请重新读取剪贴板'
        }
        return res
      }
      const totalChunks = Math.max(1, Math.ceil(entry.bytes.byteLength / IPC_CHUNK_RAW_BYTES))
      if (msg.chunkIndex < 0 || msg.chunkIndex >= totalChunks) {
        completedWorkbenchBuffers.delete(msg.token)
        const res: BgReadCompletedArchiveChunkResponse = { ok: false, error: '无效的归档分片索引' }
        return res
      }
      const start = msg.chunkIndex * IPC_CHUNK_RAW_BYTES
      const end = Math.min(entry.bytes.byteLength, start + IPC_CHUNK_RAW_BYTES)
      const slice = entry.bytes.subarray(start, end)
      if (msg.chunkIndex === totalChunks - 1) {
        completedWorkbenchBuffers.delete(msg.token)
      }
      const res: BgReadCompletedArchiveChunkResponse = {
        ok: true,
        dataBase64: bytesToBase64(slice),
        chunkIndex: msg.chunkIndex,
        totalChunks
      }
      return res
    }

    case 'bg:nativeStatus': {
      const runtimeId = getRuntimeIdentity()?.id
      const extensionId = typeof runtimeId === 'string' ? runtimeId : ''
      const status = await nativeBridge.getStatus(extensionId)
      return { ok: true, status }
    }

    case 'bg:getExtensionId': {
      const runtimeId = getRuntimeIdentity()?.id
      const extensionId = typeof runtimeId === 'string' ? runtimeId : ''
      return { ok: true, extensionId }
    }

    case 'bg:nativeListItems': {
      try {
        const res = await nativeBridge.listOrSearchItemsPage({
          kind: msg.kind || 'all',
          query: msg.query || '',
          offset: msg.offset,
          limit: msg.limit,
          includeStats: msg.includeStats
        })
        const out: BgNativeListResponse = {
          ok: true,
          connected: true,
          dbPath: res.dbPath,
          items: res.items,
          ...(res.stats ? { stats: res.stats } : {}),
          totalMatched: res.totalMatched,
          hasMore: res.hasMore,
          nextOffset: res.nextOffset
        }
        return out
      } catch (err) {
        const out: BgNativeListResponse = {
          ok: false,
          connected: false,
          items: [],
          error: err instanceof Error ? err.message : String(err)
        }
        return out
      }
    }

    case 'bg:nativeExportItems': {
      try {
        const { header, bytes } = await nativeBridge.exportItems(msg.itemIds, msg.restoreMode, {
          redactSecrets: Boolean(msg.redactSecrets),
          allowExcludedPlainText: msg.intent === 'workbench' && !msg.redactSecrets
        })
        if (msg.intent === 'inject') {
          let injectResult: BgArchiveInjectResult
          try {
            injectResult = await restoreNativePayloadAndInject(header, bytes, {
              restoreMode: msg.restoreMode,
              tabId: msg.tabId
            })
          } catch (err) {
            injectResult = {
              ok: false,
              error: err instanceof Error ? err.message : String(err)
            }
          }
          if (injectResult.blockedBySecretScan) {
            const out: BgNativeExportResponse = {
              ok: false,
              intent: 'inject',
              archiveName: header.archiveName,
              isPlainText: header.isPlainText,
              blockedBySecretScan: true,
              injectResult,
              error: injectResult.error
            }
            return out
          }
          const recoveryPayload = injectResult.ok
            ? { totalBytes: bytes.byteLength }
            : header.isPlainText
              ? { text: new TextDecoder().decode(bytes), totalBytes: bytes.byteLength }
              : attachZipPayloadToResponse(bytes, 'nm')
          const out: BgNativeExportResponse = {
            ok: true,
            intent: 'inject',
            archiveName: header.archiveName,
            isPlainText: header.isPlainText,
            ...recoveryPayload,
            injectResult,
            error: injectResult.error
          }
          return out
        }

        if (header.isPlainText) {
          const out: BgNativeExportResponse = {
            ok: true,
            intent: 'workbench',
            archiveName: header.archiveName,
            isPlainText: true,
            text: new TextDecoder().decode(bytes),
            totalBytes: bytes.byteLength
          }
          return out
        }

        const out: BgNativeExportResponse = {
          ok: true,
          intent: 'workbench',
          archiveName: header.archiveName,
          isPlainText: false,
          ...attachZipPayloadToResponse(bytes, 'nm')
        }
        return out
      } catch (err) {
        const out: BgNativeExportResponse = {
          ok: false,
          intent: msg.intent,
          error: err instanceof Error ? err.message : String(err)
        }
        return out
      }
    }

    case 'bg:getSettings':
      return { ok: true, settings: await loadSettings() }

    case 'bg:saveSettings': {
      const updated = await saveSettings(msg.patch)
      void broadcastSettingsToTabs(updated)
      return { ok: true, settings: updated }
    }

    case 'bg:broadcastSettings': {
      void broadcastSettingsToTabs(msg.settings)
      return { ok: true }
    }

    case 'bg:getActiveTabInfo': {
      const tab = await queryActiveTabForWindow(msg.windowId)
      const status = classifyActiveTab(tab)
      const out: BgActiveTabInfoResponse = { ok: true, status, tab }
      return out
    }

    case 'bg:openSidePanel': {
      const senderTabId = typeof sender?.tab?.id === 'number' && sender.tab.id >= 0 ? sender.tab.id : undefined
      if (!privileged && senderTabId === undefined) {
        const out: BgOpenSidePanelResponse = { ok: false, error: 'Missing sender tab' }
        return out
      }
      const api = getExtApi()
      try {
        if (isFirefoxRuntime() || typeof api?.sidebarAction?.open === 'function') {
          if (typeof api?.sidebarAction?.open !== 'function') {
            return { ok: false, error: 'Sidebar API unavailable' } satisfies BgOpenSidePanelResponse
          }
          await api.sidebarAction.open()
          return { ok: true } satisfies BgOpenSidePanelResponse
        }
        if (typeof api?.sidePanel?.open === 'function') {
          const targetTabId = senderTabId ?? (privileged ? (await queryActiveTab())?.id : undefined)
          if (typeof targetTabId === 'number' && targetTabId >= 0) {
            await api.sidePanel.open({ tabId: targetTabId })
            return { ok: true } satisfies BgOpenSidePanelResponse
          }
          const senderWindowId =
            typeof sender?.tab?.windowId === 'number' && sender.tab.windowId >= 0 ? sender.tab.windowId : undefined
          if (senderWindowId !== undefined) {
            await api.sidePanel.open({ windowId: senderWindowId })
            return { ok: true } satisfies BgOpenSidePanelResponse
          }
          return { ok: false, error: 'Missing active tab' } satisfies BgOpenSidePanelResponse
        }
        return { ok: false, error: 'Side panel API unavailable' } satisfies BgOpenSidePanelResponse
      } catch (err) {
        return {
          ok: false,
          error: err instanceof Error ? err.message : String(err)
        } satisfies BgOpenSidePanelResponse
      }
    }

    default:
      return { ok: false, error: 'Unknown background message' }
  }
}

// Chromium Side Panel auto-open on action click
if (extApi?.sidePanel?.setPanelBehavior) {
  try {
    extApi.sidePanel.setPanelBehavior({ openPanelOnActionClick: true }).catch(() => {})
  } catch {}
}

// Firefox Sidebar toggle on toolbar click
if (isFirefoxRuntime() && extApi?.action?.onClicked) {
  extApi.action.onClicked.addListener(() => {
    try {
      extApi?.sidebarAction?.toggle?.()
    } catch {}
  })
}

// Context menus (MV3 Promise API; Promise.resolve also handles Chromium 114-122 returning undefined)
function createContextMenus(): void {
  const defs = [
    {
      id: 'cliprelay-inject-default',
      title: 'ClipRelay: 剪贴板一键还原并注入（默认模式）',
      contexts: ['editable', 'page']
    },
    {
      id: 'cliprelay-inject-zip',
      title: 'ClipRelay: 还原为 📦 完整目录树 ZIP 注入',
      contexts: ['editable', 'page']
    },
    {
      id: 'cliprelay-inject-hybrid',
      title: 'ClipRelay: 还原为 📄 代码 .md + 🖼 媒体独立附件注入',
      contexts: ['editable', 'page']
    }
  ]
  for (const def of defs) {
    try {
      extApi.contextMenus?.create?.(def)
    } catch {}
  }
}

extApi?.runtime?.onInstalled?.addListener(() => {
  try {
    const removeAll = extApi?.contextMenus?.removeAll
    if (!removeAll) {
      createContextMenus()
      return
    }
    Promise.resolve(removeAll.call(extApi.contextMenus))
      .catch(() => {})
      .finally(() => createContextMenus())
  } catch {}
})

function flashActionErrorBadge(tabId: number, err: unknown): void {
  const detail = err instanceof Error ? err.message : String(err)
  console.warn('[ClipRelay]', detail)
  try {
    extApi.action?.setBadgeBackgroundColor?.({ tabId, color: '#D70015' })
    extApi.action?.setBadgeText?.({ tabId, text: '!' })
    extApi.action?.setTitle?.({ tabId, title: `ClipRelay: ${detail}` })
    setTimeout(() => {
      try {
        extApi.action?.setBadgeText?.({ tabId, text: '' })
        extApi.action?.setTitle?.({ tabId, title: 'ClipRelay' })
      } catch {}
    }, 3500)
  } catch {}
}

extApi?.contextMenus?.onClicked?.addListener(async (info: any, tab: any) => {
  const tabId = tab?.id
  if (typeof tabId !== 'number') return
  try {
    await ensureContentScriptOnTab(tabId, tab?.url)
    if (info.menuItemId === 'cliprelay-inject-default') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile' })
    } else if (info.menuItemId === 'cliprelay-inject-zip') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile', restoreMode: 'zip' })
    } else if (info.menuItemId === 'cliprelay-inject-hybrid') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile', restoreMode: 'hybrid_md' })
    }
  } catch (err) {
    flashActionErrorBadge(tabId, err)
  }
})

// Keyboard shortcuts
extApi?.commands?.onCommand?.addListener(async (command: string) => {
  const tab = await queryActiveTab()
  const tabId = tab?.id
  if (typeof tabId !== 'number') return
  try {
    await ensureContentScriptOnTab(tabId, tab?.url)
    if (command === 'quick-inject-default') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile' })
    } else if (command === 'quick-inject-zip') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile', restoreMode: 'zip' })
    }
  } catch (err) {
    flashActionErrorBadge(tabId, err)
  }
})

const activeTabStatusCoordinator = new ActiveTabStatusCoordinator(({ status, windowId }) => {
  broadcastSidepanelEvent({
    type: 'sp:activeTabChanged',
    status,
    ...(windowId !== undefined ? { windowId } : {})
  })
})

async function queryActiveTabForWindow(windowId?: number): Promise<TabLike | null> {
  if (typeof windowId === 'number' && windowId >= 0) {
    try {
      const tabs = await getExtApi()?.tabs?.query?.({ active: true, windowId })
      return tabs?.[0] ?? null
    } catch {
      return null
    }
  }
  return queryActiveTab()
}

// Live active tab readiness updates pushed passively to the sidepanel
extApi?.tabs?.onActivated?.addListener((activeInfo: { tabId?: number; windowId?: number }) => {
  void activeTabStatusCoordinator.publishAsync(activeInfo?.windowId, async () =>
    typeof activeInfo?.tabId === 'number'
      ? ((await getTabById(activeInfo.tabId)) ?? (await queryActiveTabForWindow(activeInfo.windowId)))
      : await queryActiveTabForWindow(activeInfo?.windowId)
  )
})

extApi?.tabs?.onUpdated?.addListener(
  (tabId: number, changeInfo: { url?: string; status?: string }, tab?: TabLike & { active?: boolean }) => {
    if (!tab?.active) return
    if (changeInfo?.url === undefined && changeInfo?.status !== 'loading' && changeInfo?.status !== 'complete') {
      return
    }
    activeTabStatusCoordinator.publishSync(
      {
        id: tab.id ?? tabId,
        windowId: tab.windowId,
        url: changeInfo.url ?? tab.url,
        pendingUrl: tab.pendingUrl,
        title: tab.title
      },
      tab.windowId
    )
  }
)

extApi?.windows?.onFocusChanged?.addListener((windowId: number) => {
  const noneId = typeof extApi?.windows?.WINDOW_ID_NONE === 'number' ? extApi.windows.WINDOW_ID_NONE : -1
  if (windowId === noneId) return
  void activeTabStatusCoordinator.publishAsync(windowId, () => queryActiveTabForWindow(windowId))
})

extApi?.windows?.onRemoved?.addListener((windowId: number) => {
  activeTabStatusCoordinator.clearWindow(windowId)
})

extApi?.runtime?.onMessage?.addListener((msg: BgRequest, sender: any, sendResponse: (res: any) => void) => {
  if (!msg || typeof msg.type !== 'string' || !msg.type.startsWith('bg:')) return false
  const promise = handleBgRequest(msg, sender)
  if (isFirefoxRuntime()) {
    return promise
  }
  void promise.then(sendResponse, (err) => {
    sendResponse({ ok: false, error: err instanceof Error ? err.message : String(err) })
  })
  return true
})
