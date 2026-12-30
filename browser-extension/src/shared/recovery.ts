import type { PillAction } from '../content/overlay'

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
  if (files.length === 0) return 'Download'
  const allZip = files.every((f) => {
    const fileName = (f.name ?? f.fileName ?? '').toLowerCase()
    const mimeType = (f.type ?? f.mimeType ?? '').toLowerCase()
    return fileName.endsWith('.zip') || mimeType === 'application/zip' || mimeType === 'application/x-zip-compressed'
  })
  return allZip ? 'Download .zip' : 'Download'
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
      label: 'Retry',
      primary: true,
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
