import {
  base64ToBytes,
  bytesToBase64,
  decodeSinglePartArchive,
  probeArchiveEnvelope
} from '../../../protocol/ts/archiveEnvelope'
import { estimateBlockClipForChat, mergeParsedFiles, parseBlockClipText } from '../../../protocol/ts/blockclipParser'
import { formatBytes, makeTextFileName, utf8ByteLength } from '../../../protocol/ts/fileNaming'
import { buildSingleMarkdownText } from '../../../protocol/ts/markdownPacker'
import { scanTextForSecrets } from '../../../protocol/ts/secretScanner'
import { estimateEntryTokens } from '../../../protocol/ts/tokenEstimator'
import { type ExtractedZipFile, readZipArchive } from '../../../protocol/ts/zipReader'
import { buildRestoreAttachments, splitPlainTextAttachment } from '../shared/archiveRestore'
import { sendRuntimeMessage } from '../shared/browserApi'
import {
  type ArchiveTransferIntent,
  type BgPendingArchiveResponse,
  type BgPushArchivePartResponse,
  type BgReadCompletedArchiveChunkResponse,
  DIRECT_IPC_MAX_RAW_BYTES,
  IPC_CHUNK_RAW_BYTES,
  type PendingArchiveSummary
} from '../shared/messages'
import {
  getDownloadActionLabel,
  type RecoveryAttachment,
  reconstructQuickInjectRecoveryPayload,
  SidepanelRecoveryState,
  type ZipPayloadResponseLike
} from '../shared/recovery'
import type { ExtensionSettings, RestoreMode } from '../shared/settings'
import { $, setStatus, triggerDownload } from './dom'
import type { WorkbenchItem, WorkbenchStore } from './workbenchStore'

const DEFAULT_RECOVERY_LABEL = '注入失败，可重试或下载本地手动上传'

export interface TransferControllerDeps {
  isDemoMode: boolean
  store: WorkbenchStore
  getSettings: () => ExtensionSettings
  getMaxAttachmentBytes: () => number
  mergeIntoWorkbench: (incoming: WorkbenchItem[]) => number
  setManualPasteExpanded: (expanded: boolean, focusInput?: boolean) => void
  setPasteInputValue: (value: string) => void
  updatePlainTextControls: (options?: { immediateScan?: boolean }) => void
}

export interface TransferController {
  clearRecoveryActions: () => void
  showRecoveryActions: (attachments: RecoveryAttachment[], summary: string, sourceLabel: string) => void
  updateMultipartBanner: (pending?: PendingArchiveSummary | null) => void
  syncPendingArchiveFromBackground: () => Promise<void>
  clearPendingArchiveInBackground: (id?: string) => Promise<void>
  loadZipBytesIntoWorkbench: (zipBytes: Uint8Array, name: string) => Promise<void>
  importArchiveEnvelope: (rawText: string) => Promise<'stored' | 'injected' | 'partial' | 'error'>
  importBlockClipText: (rawText: string) => number
  injectAttachmentsIntoActiveTab: (
    attachments: RecoveryAttachment[],
    summary: string,
    sourceLabel?: string
  ) => Promise<boolean>
  handleWorkbenchExport: (downloadOnly: boolean) => Promise<void>
  handleClipboardQuickInject: () => Promise<void>
  handleMultipartNext: () => Promise<void>
  handleReadClipboardIntoWorkbench: () => Promise<void>
  handleCopyMergedMarkdown: () => Promise<void>
  bindEvents: () => void
}

interface TransferContext {
  deps: TransferControllerDeps
  currentPendingArchive: PendingArchiveSummary | null
  recoveryState: SidepanelRecoveryState
  injectingAttachments: boolean
}

export async function readWorkbenchZipFromBgResponse(res: ZipPayloadResponseLike): Promise<Uint8Array> {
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

function clearRecoveryActions(ctx: TransferContext): void {
  ctx.recoveryState.clear()
  document.getElementById('status-recovery-bar')?.classList.add('hidden')
}

function showRecoveryActions(
  ctx: TransferContext,
  attachments: RecoveryAttachment[],
  summary: string,
  sourceLabel: string
): void {
  ctx.recoveryState.set({ attachments, summary, sourceLabel })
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

function updateMultipartBanner(
  ctx: TransferContext,
  pending: PendingArchiveSummary | null = ctx.currentPendingArchive
): void {
  ctx.currentPendingArchive = pending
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

async function syncPendingArchiveFromBackground(ctx: TransferContext): Promise<void> {
  if (ctx.deps.isDemoMode) {
    updateMultipartBanner(ctx, null)
    return
  }
  try {
    const res = await sendRuntimeMessage<BgPendingArchiveResponse>({ type: 'bg:getPendingArchive' })
    updateMultipartBanner(ctx, res?.ok ? (res.pending ?? null) : null)
  } catch {
    updateMultipartBanner(ctx, null)
  }
}

async function clearPendingArchiveInBackground(ctx: TransferContext, id?: string): Promise<void> {
  if (ctx.deps.isDemoMode) {
    updateMultipartBanner(ctx, null)
    return
  }
  try {
    const res = await sendRuntimeMessage<BgPendingArchiveResponse>({ type: 'bg:clearPendingArchive', id })
    updateMultipartBanner(ctx, res?.ok ? (res.pending ?? null) : null)
  } catch {
    updateMultipartBanner(ctx, null)
  }
}

async function loadZipBytesIntoWorkbench(ctx: TransferContext, zipBytes: Uint8Array, name: string): Promise<void> {
  const { store, mergeIntoWorkbench } = ctx.deps
  const extracted = await readZipArchive(zipBytes)
  const incoming: WorkbenchItem[] = extracted.map((f) => ({
    id: store.nextId('arc'),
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

  const wasEmpty = store.getItems().length === 0
  mergeIntoWorkbench(incoming)
  store.setLastArchiveSource(wasEmpty ? { bytes: zipBytes, name, initialCount: incoming.length } : null)

  $('plain-text-controls').classList.add('hidden')
  const mediaCount = incoming.filter((i) => i.isMedia).length
  setStatus(
    `✅ 已无损还原 ${name}：${incoming.length} 个文件${mediaCount > 0 ? `（含 ${mediaCount} 个图片/非文本）` : ''}`
  )
}

async function reportQuickInjectResult(ctx: TransferContext, res: BgPushArchivePartResponse): Promise<boolean> {
  const injectRes = res.injectResult
  if (injectRes?.ok) {
    clearRecoveryActions(ctx)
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
    const recoveryPayload = await reconstructQuickInjectRecoveryPayload(
      res,
      ctx.deps.getSettings(),
      readWorkbenchZipFromBgResponse
    )
    if (recoveryPayload) {
      showRecoveryActions(ctx, recoveryPayload.attachments, recoveryPayload.summary, recoveryPayload.sourceLabel)
    } else {
      clearRecoveryActions(ctx)
    }
  } catch {
    clearRecoveryActions(ctx)
  }
  setStatus(`⚠️ 页面未接受注入：${injectRes?.error || '请刷新 AI 网页后重试'}`)
  return false
}

async function pushArchivePartToBackground(
  ctx: TransferContext,
  rawText: string,
  options: { intent?: ArchiveTransferIntent; restoreMode?: RestoreMode; customName?: string } = {}
): Promise<'stored' | 'injected' | 'partial' | 'error'> {
  if (ctx.deps.isDemoMode) {
    const decoded = await decodeSinglePartArchive(rawText)
    await loadZipBytesIntoWorkbench(ctx, decoded.zipBytes, decoded.header.name)
    return 'stored'
  }

  const res = await sendRuntimeMessage<BgPushArchivePartResponse>({
    type: 'bg:pushArchivePart',
    rawText,
    intent: options.intent,
    restoreMode: options.restoreMode,
    customName: options.customName
  })

  updateMultipartBanner(ctx, res?.pending ?? null)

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
    const injected = await reportQuickInjectResult(ctx, res)
    return injected ? 'injected' : 'error'
  }

  const zipBytes = await readWorkbenchZipFromBgResponse(res)
  await loadZipBytesIntoWorkbench(ctx, zipBytes, res.progress?.name || 'archive.zip')
  return 'stored'
}

async function importArchiveEnvelope(
  ctx: TransferContext,
  rawText: string
): Promise<'stored' | 'injected' | 'partial' | 'error'> {
  return pushArchivePartToBackground(ctx, rawText, {
    intent: 'workbench_load',
    restoreMode: ctx.deps.getSettings().restoreMode,
    customName: $<HTMLInputElement>('pack-custom-name').value.trim()
  })
}

function importBlockClipText(ctx: TransferContext, rawText: string): number {
  const { store, mergeIntoWorkbench } = ctx.deps
  const parsed = parseBlockClipText(rawText)
  const merged = mergeParsedFiles(parsed)
  if (merged.length === 0) return 0

  const encoder = new TextEncoder()
  const incoming: WorkbenchItem[] = merged.map((m) => ({
    id: store.nextId('bc'),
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
  store.setLastArchiveSource(null)
  mergeIntoWorkbench(incoming)
  $('plain-text-controls').classList.add('hidden')
  setStatus(`✅ 已解析 ${merged.length} 个代码文件（当前共 ${store.getItems().length} 个，可继续粘贴叠加）`)
  return merged.length
}

async function injectAttachmentsIntoActiveTab(
  ctx: TransferContext,
  attachments: RecoveryAttachment[],
  summary: string,
  sourceLabel = 'ClipRelay'
): Promise<boolean> {
  if (ctx.injectingAttachments) {
    setStatus('正在注入上一批附件，请稍候…')
    return false
  }
  clearRecoveryActions(ctx)
  ctx.injectingAttachments = true
  const totalBytes = attachments.reduce((s, a) => s + a.bytes.byteLength, 0)
  if (ctx.deps.isDemoMode) {
    ctx.injectingAttachments = false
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
      clearRecoveryActions(ctx)
      const okCount = injectRes.injectedCount ?? attachments.length
      const partialNote =
        injectRes.failedCount && injectRes.failedCount > 0 ? `（失败 ${injectRes.failedCount} 个）` : ''
      setStatus(
        `✅ 已注入 ${summary}（${okCount}/${attachments.length} 个附件${partialNote} · ${formatBytes(totalBytes)} · ${injectRes.strategy || 'auto'}）`
      )
      return true
    }
    showRecoveryActions(ctx, attachments, summary, sourceLabel)
    setStatus(`⚠️ 页面未接受注入：${injectRes?.error || '请刷新 AI 网页后重试'}`)
    return false
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err)
    showRecoveryActions(ctx, attachments, summary, sourceLabel)
    setStatus(`⚠️ 注入失败：${detail || '请先打开并刷新 AI 网页后重试'}`)
    return false
  } finally {
    ctx.injectingAttachments = false
  }
}

async function handleWorkbenchExport(ctx: TransferContext, downloadOnly: boolean): Promise<void> {
  const { store, getSettings, getMaxAttachmentBytes } = ctx.deps
  const btn = $<HTMLButtonElement>('btn-inject-pack')
  btn.disabled = true
  try {
    const chosen = store.getChosenItems()
    if (chosen.length === 0) {
      setStatus('请先读入或粘贴并至少勾选 1 个文件')
      return
    }
    const settings = getSettings()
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
    const canReuseRawZip = store.canReuseRawZip(settings.restoreMode)
    const lastArchiveSource = store.getLastArchiveSource()

    const out = await buildRestoreAttachments(
      extracted,
      settings.restoreMode,
      customName,
      canReuseRawZip ? lastArchiveSource?.bytes : undefined,
      canReuseRawZip ? lastArchiveSource?.name : undefined,
      { maxAttachmentBytes: getMaxAttachmentBytes() }
    )

    if (downloadOnly) {
      for (const att of out.attachments) {
        triggerDownload(att.bytes, att.fileName, att.mimeType)
      }
      setStatus(`✅ 已导出 ${out.attachments.length} 个文件 (${out.summary})`)
    } else {
      await injectAttachmentsIntoActiveTab(ctx, out.attachments, out.summary, 'ClipRelay')
    }
  } catch (err) {
    setStatus(`❌ 导出失败：${err instanceof Error ? err.message : String(err)}`)
  } finally {
    btn.disabled = false
  }
}

async function handleClipboardQuickInject(ctx: TransferContext): Promise<void> {
  const {
    isDemoMode,
    store,
    getSettings,
    getMaxAttachmentBytes,
    setManualPasteExpanded,
    setPasteInputValue,
    updatePlainTextControls
  } = ctx.deps
  const btn = $<HTMLButtonElement>('btn-clip-quick-inject')
  btn.disabled = true
  try {
    const settings = getSettings()
    let txt = ''
    if (isDemoMode) {
      // Demo: build quick output directly from current demo items or synthetic snippet
      const chosen = store.getChosenItems()
      if (chosen.length > 0) {
        await handleWorkbenchExport(ctx, false)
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
      await pushArchivePartToBackground(ctx, txt, {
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
            maxAttachmentBytes: getMaxAttachmentBytes()
          }
        )
        await injectAttachmentsIntoActiveTab(ctx, restored.attachments, restored.summary, 'BlockClip')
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
    await injectAttachmentsIntoActiveTab(ctx, attachments, summary, 'Text')
  } catch (err) {
    await syncPendingArchiveFromBackground(ctx)
    setStatus(`❌ 剪贴板解析失败：${err instanceof Error ? err.message : String(err)}`)
  } finally {
    btn.disabled = false
  }
}

async function handleMultipartNext(ctx: TransferContext): Promise<void> {
  const btn = $<HTMLButtonElement>('btn-multipart-next')
  btn.disabled = true
  try {
    let txt: string
    try {
      txt = await navigator.clipboard.readText()
    } catch {
      ctx.deps.setManualPasteExpanded(true, true)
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
    await pushArchivePartToBackground(ctx, txt)
  } catch (err) {
    await syncPendingArchiveFromBackground(ctx)
    setStatus(`❌ 分片解析失败：${err instanceof Error ? err.message : String(err)}`)
  } finally {
    btn.disabled = false
  }
}

async function handleReadClipboardIntoWorkbench(ctx: TransferContext): Promise<void> {
  let txt: string
  try {
    txt = await navigator.clipboard.readText()
  } catch {
    ctx.deps.setManualPasteExpanded(true, true)
    setStatus('自动读剪贴板受限，已展开手动粘贴框，请直接 Ctrl+V')
    return
  }

  if (!txt?.trim()) {
    setStatus('剪贴板为空')
    return
  }
  try {
    if (probeArchiveEnvelope(txt).match) {
      await importArchiveEnvelope(ctx, txt)
      return
    }
    const count = importBlockClipText(ctx, txt)
    if (count === 0) {
      ctx.deps.setManualPasteExpanded(true, false)
      ctx.deps.setPasteInputValue(txt)
      ctx.deps.updatePlainTextControls()
      setStatus('已读取纯文本，可在下方设置文件名与后缀后直接注入或导出')
    }
  } catch (err) {
    await syncPendingArchiveFromBackground(ctx)
    setStatus(`❌ 解析失败：${err instanceof Error ? err.message : String(err)}`)
  }
}

async function handleCopyMergedMarkdown(ctx: TransferContext): Promise<void> {
  const chosen = ctx.deps.store.getChosenItems()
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
    ctx.deps.setManualPasteExpanded(true, true)
    ctx.deps.setPasteInputValue(md)
    ctx.deps.updatePlainTextControls()
    setStatus('自动写剪贴板受限，已放入下方文本框供手动复制或直接注入')
  }
}

function bindTransferEvents(ctx: TransferContext): void {
  $('btn-recovery-retry').addEventListener('click', () => {
    if (ctx.injectingAttachments) return
    const payload = ctx.recoveryState.take()
    if (!payload) return
    const retryBtn = $<HTMLButtonElement>('btn-recovery-retry')
    retryBtn.disabled = true
    void injectAttachmentsIntoActiveTab(ctx, payload.attachments, payload.summary, payload.sourceLabel).finally(() => {
      retryBtn.disabled = false
    })
  })

  $('btn-recovery-download').addEventListener('click', () => {
    const payload = ctx.recoveryState.take()
    clearRecoveryActions(ctx)
    if (!payload) return
    for (const att of payload.attachments) {
      triggerDownload(att.bytes, att.fileName, att.mimeType)
    }
    setStatus(`✅ 已下载 ${payload.attachments.length} 个文件 (${payload.summary})`)
  })

  $('btn-recovery-dismiss').addEventListener('click', () => {
    clearRecoveryActions(ctx)
  })

  $('btn-clip-quick-inject').addEventListener('click', () => void handleClipboardQuickInject(ctx))
  $('btn-paste-bc').addEventListener('click', () => void handleReadClipboardIntoWorkbench(ctx))
  $('btn-multipart-next').addEventListener('click', () => void handleMultipartNext(ctx))
  $('btn-multipart-cancel').addEventListener('click', () => {
    void clearPendingArchiveInBackground(ctx, ctx.currentPendingArchive?.id).then(() => {
      setStatus('已取消分片接收')
    })
  })

  $('btn-inject-pack').addEventListener('click', () => void handleWorkbenchExport(ctx, false))
  $('btn-copy-md').addEventListener('click', () => void handleCopyMergedMarkdown(ctx))
  $('btn-download-pack').addEventListener('click', () => void handleWorkbenchExport(ctx, true))
}

export function createTransferController(deps: TransferControllerDeps): TransferController {
  const ctx: TransferContext = {
    deps,
    currentPendingArchive: null,
    recoveryState: new SidepanelRecoveryState(),
    injectingAttachments: false
  }

  return {
    clearRecoveryActions: () => clearRecoveryActions(ctx),
    showRecoveryActions: (attachments, summary, sourceLabel) =>
      showRecoveryActions(ctx, attachments, summary, sourceLabel),
    updateMultipartBanner: (pending) => updateMultipartBanner(ctx, pending),
    syncPendingArchiveFromBackground: () => syncPendingArchiveFromBackground(ctx),
    clearPendingArchiveInBackground: (id) => clearPendingArchiveInBackground(ctx, id),
    loadZipBytesIntoWorkbench: (zipBytes, name) => loadZipBytesIntoWorkbench(ctx, zipBytes, name),
    importArchiveEnvelope: (rawText) => importArchiveEnvelope(ctx, rawText),
    importBlockClipText: (rawText) => importBlockClipText(ctx, rawText),
    injectAttachmentsIntoActiveTab: (attachments, summary, sourceLabel) =>
      injectAttachmentsIntoActiveTab(ctx, attachments, summary, sourceLabel),
    handleWorkbenchExport: (downloadOnly) => handleWorkbenchExport(ctx, downloadOnly),
    handleClipboardQuickInject: () => handleClipboardQuickInject(ctx),
    handleMultipartNext: () => handleMultipartNext(ctx),
    handleReadClipboardIntoWorkbench: () => handleReadClipboardIntoWorkbench(ctx),
    handleCopyMergedMarkdown: () => handleCopyMergedMarkdown(ctx),
    bindEvents: () => bindTransferEvents(ctx)
  }
}
