import { makeTextFileName } from '../../../protocol/ts/fileNaming'
import {
  type RedactionResult,
  redactSecretsInText,
  type SecretScanResult,
  scanTextForSecrets
} from '../../../protocol/ts/secretScanner'
import type { PillAction } from '../content/overlay'
import { restoreZipBytesToAttachments, splitPlainTextAttachment } from './archiveRestore'
import type { BgNativeExportResponse, BgPushArchivePartResponse } from './messages'
import type { ExtensionSettings } from './settings'

export interface NamedPayloadLike {
  name?: string
  fileName?: string
  type?: string
  mimeType?: string
}

export interface RecoveryAttachment {
  fileName: string
  mimeType: string
  bytes: Uint8Array
}

export interface FailedInjectionPayload {
  attachments: RecoveryAttachment[]
  summary: string
  sourceLabel: string
}

export function getDownloadActionLabel(files: readonly NamedPayloadLike[]): string {
  if (files.length === 0) return '下载'
  const allZip = files.every((f) => {
    const fileName = (f.name ?? f.fileName ?? '').toLowerCase()
    const mimeType = (f.type ?? f.mimeType ?? '').toLowerCase()
    return fileName.endsWith('.zip') || mimeType === 'application/zip' || mimeType === 'application/x-zip-compressed'
  })
  return allZip ? '下载 .zip' : '下载'
}

export function downloadFilesLocally(files: readonly File[], revokeDelayMs = 30_000): void {
  const container = document.body || document.documentElement
  for (const file of files) {
    const url = URL.createObjectURL(file)
    const a = document.createElement('a')
    a.href = url
    a.download = file.name
    if (a.style) a.style.display = 'none'
    container?.appendChild?.(a)
    a.click()
    a.remove?.()
    if (revokeDelayMs <= 0) {
      URL.revokeObjectURL(url)
    } else {
      setTimeout(() => URL.revokeObjectURL(url), revokeDelayMs)
    }
  }
}

export interface DeliveryErrorRecoveryOptions {
  isBusy: () => boolean
  takeFailedPayload: () => { files: File[]; label: string } | null
  onRetry: (files: File[], label: string) => void
  onDownload?: (files: File[]) => void
  files: readonly NamedPayloadLike[]
}

export function buildDeliveryErrorActions(opts: DeliveryErrorRecoveryOptions): PillAction[] {
  const downloadLabel = getDownloadActionLabel(opts.files)
  const download = opts.onDownload ?? ((files: File[]) => downloadFilesLocally(files))
  return [
    {
      label: '重试',
      primary: true,
      canClick: () => !opts.isBusy(),
      onClick: () => {
        if (opts.isBusy()) return
        const failed = opts.takeFailedPayload()
        if (!failed) return
        opts.onRetry(failed.files, failed.label)
      }
    },
    {
      label: downloadLabel,
      onClick: () => {
        const failed = opts.takeFailedPayload()
        if (!failed) return
        download(failed.files)
      }
    }
  ]
}

export const SIDE_PANEL_FALLBACK_HINT = '无法自动打开侧边栏，请点击浏览器工具栏中的 ClipRelay 图标打开'

export function formatSecretBlockedToastMessage(matchCount: number, rules: readonly string[]): string {
  const rulesLabel = rules.slice(0, 3).join(', ')
  return `⚠️ 检测到纯文本包含 ${matchCount} 处敏感密钥（${rulesLabel}），已拦截自动注入`
}

export interface SecretBlockedPayload {
  text: string
  customName: string
  matchCount: number
}

export type VerifiedRedactionResult =
  | {
      ok: true
      redactedText: string
      matchCount: number
      rules: string[]
    }
  | {
      ok: false
      reason: 'zero_redacted' | 'residual_secrets'
      residualCount: number
      residualRules: string[]
      errorMessage: string
    }

export function verifyPlainTextRedaction(
  text: string,
  redactFn: (input: string) => RedactionResult = redactSecretsInText,
  scanFn: (input: string) => SecretScanResult = scanTextForSecrets
): VerifiedRedactionResult {
  const redacted = redactFn(text)
  if (redacted.matchCount <= 0) {
    return {
      ok: false,
      reason: 'zero_redacted',
      residualCount: 0,
      residualRules: [],
      errorMessage: '❌ 自动脱敏未生效（未替换任何敏感密钥），已中止注入，请打开侧边栏手动处理'
    }
  }
  const rescan = scanFn(redacted.redactedText)
  if (rescan.matchCount > 0) {
    const rulesLabel = rescan.rules.slice(0, 3).join(', ')
    const detail = rulesLabel ? `（${rulesLabel}）` : ''
    return {
      ok: false,
      reason: 'residual_secrets',
      residualCount: rescan.matchCount,
      residualRules: rescan.rules,
      errorMessage: `❌ 脱敏复检仍检测到 ${rescan.matchCount} 处敏感密钥${detail}，已中止注入，请打开侧边栏手动处理`
    }
  }
  return {
    ok: true,
    redactedText: redacted.redactedText,
    matchCount: redacted.matchCount,
    rules: redacted.rules
  }
}

export interface SecretBlockedRecoveryOptions {
  isBusy: () => boolean
  takePendingSecret: () => SecretBlockedPayload | null
  clearPendingSecret: () => void
  onRedactAndAttach: (payload: SecretBlockedPayload) => void
  onOpenSidePanel: () => void
}

export function buildSecretBlockedActions(opts: SecretBlockedRecoveryOptions): PillAction[] {
  return [
    {
      label: '脱敏并附加',
      primary: true,
      canClick: () => !opts.isBusy(),
      onClick: () => {
        if (opts.isBusy()) return
        const pending = opts.takePendingSecret()
        if (!pending) return
        opts.onRedactAndAttach(pending)
      }
    },
    {
      label: '打开侧边栏',
      onClick: () => {
        opts.clearPendingSecret()
        opts.onOpenSidePanel()
      }
    }
  ]
}

export function shouldShowArchiveInjectFallbackToast(
  injectResult: { ok?: boolean; error?: string } | undefined,
  hasActiveFailedDelivery: boolean
): boolean {
  return Boolean(injectResult && !injectResult.ok) && !hasActiveFailedDelivery
}

export type ZipPayloadResponseLike = Pick<BgPushArchivePartResponse, 'zipBase64' | 'downloadToken' | 'totalChunks'>

export interface RecoveryRestoreSettings
  extends Pick<
    ExtensionSettings,
    'restoreMode' | 'excludeSensitiveByDefault' | 'maxAttachmentSizeMb' | 'defaultTextExt' | 'smartFileName'
  > {}

export async function reconstructQuickInjectRecoveryPayload(
  res: BgPushArchivePartResponse,
  settings: RecoveryRestoreSettings,
  readZipBytes: (response: ZipPayloadResponseLike) => Promise<Uint8Array>
): Promise<FailedInjectionPayload | null> {
  if (!res.zipBase64 && (!res.downloadToken || !res.totalChunks)) {
    return null
  }
  const zipBytes = await readZipBytes(res)
  const maxAttachmentBytes = settings.maxAttachmentSizeMb > 0 ? settings.maxAttachmentSizeMb * 1024 * 1024 : 0
  const mode = res.progress?.restoreMode ?? settings.restoreMode
  const restored = await restoreZipBytesToAttachments(
    zipBytes,
    res.progress?.name || 'archive.zip',
    mode,
    settings.excludeSensitiveByDefault,
    res.progress?.customName ?? '',
    { maxAttachmentBytes }
  )
  return {
    attachments: restored.attachments,
    summary: res.injectResult?.summary || restored.summary,
    sourceLabel: restored.summary
  }
}

export async function reconstructNativeExportRecoveryPayload(
  res: BgNativeExportResponse,
  fallbackTitle: string,
  settings: RecoveryRestoreSettings,
  readZipBytes: (response: ZipPayloadResponseLike) => Promise<Uint8Array>
): Promise<FailedInjectionPayload | null> {
  if (res.blockedBySecretScan || res.injectResult?.blockedBySecretScan) {
    return null
  }
  const maxAttachmentBytes = settings.maxAttachmentSizeMb > 0 ? settings.maxAttachmentSizeMb * 1024 * 1024 : 0
  if (res.isPlainText && typeof res.text === 'string') {
    const { fileName } = makeTextFileName(
      res.text,
      res.archiveName || fallbackTitle || '',
      settings.defaultTextExt,
      settings.smartFileName
    )
    const attachments = splitPlainTextAttachment(res.text, fileName, maxAttachmentBytes)
    const summary =
      res.injectResult?.summary || (attachments.length > 1 ? `${fileName} (${attachments.length} 份拆分)` : fileName)
    const sourceLabel = attachments.length > 1 ? `Reader (${attachments.length} parts)` : 'Reader'
    return { attachments, summary, sourceLabel }
  }

  if (!res.zipBase64 && (!res.downloadToken || !res.totalChunks)) {
    return null
  }
  const zipBytes = await readZipBytes(res)
  const restored = await restoreZipBytesToAttachments(
    zipBytes,
    res.archiveName || fallbackTitle || 'relay.zip',
    settings.restoreMode,
    settings.excludeSensitiveByDefault,
    '',
    { maxAttachmentBytes, preScanned: true }
  )
  return {
    attachments: restored.attachments,
    summary: res.injectResult?.summary || restored.summary,
    sourceLabel: restored.summary
  }
}

export class SidepanelRecoveryState {
  private payload: FailedInjectionPayload | null = null

  public set(payload: FailedInjectionPayload): void {
    this.payload = payload
  }

  public get(): FailedInjectionPayload | null {
    return this.payload
  }

  public take(): FailedInjectionPayload | null {
    const current = this.payload
    this.payload = null
    return current
  }

  public clear(): void {
    this.payload = null
  }
}
