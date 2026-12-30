import type { ExtensionSettings, RestoreMode } from './settings'

export const DIRECT_IPC_MAX_RAW_BYTES = 16 * 1024 * 1024
export const IPC_CHUNK_RAW_BYTES = 12 * 1024 * 1024

export type ArchiveTransferIntent = 'quick_inject' | 'workbench_load'

export interface PendingArchiveSummary {
  id: string
  name: string
  receivedParts: number[]
  total: number
  rawSize: number
  sha256: string
  files?: number
  mediaCount?: number
  updatedAt: number
  intent: ArchiveTransferIntent
  restoreMode?: RestoreMode
  customName?: string
  tabId?: number
}

export interface SerializedInjectFile {
  fileName: string
  mimeType: string
  dataBase64: string
}

export interface SerializedInjectChunk {
  transferId: string
  fileIndex: number
  fileCount: number
  chunkIndex: number
  totalChunks: number
  fileName: string
  mimeType: string
  dataBase64: string
  sourceLabel?: string
}

export type BgRequest =
  | {
      type: 'bg:injectFiles'
      files: SerializedInjectFile[]
      sourceLabel?: string
      tabId?: number
    }
  | ({
      type: 'bg:injectFileChunk'
      tabId?: number
    } & SerializedInjectChunk)
  | { type: 'bg:injectTextAsFile'; text: string; fileName?: string; ext?: string; tabId?: number }
  | {
      type: 'bg:pushArchivePart'
      rawText: string
      intent?: ArchiveTransferIntent
      restoreMode?: RestoreMode
      customName?: string
      tabId?: number
    }
  | { type: 'bg:getPendingArchive'; id?: string }
  | { type: 'bg:clearPendingArchive'; id?: string }
  | { type: 'bg:readCompletedArchiveChunk'; token: string; chunkIndex: number }
  | { type: 'bg:getSettings' }
  | { type: 'bg:saveSettings'; patch: Partial<ExtensionSettings> }
  | { type: 'bg:broadcastSettings'; settings: ExtensionSettings }
  | { type: 'bg:getActiveTabInfo' }

export interface BgArchiveInjectResult {
  ok: boolean
  siteId?: string
  strategy?: string
  injectedCount?: number
  failedCount?: number
  summary?: string
  totalBytes?: number
  attachmentCount?: number
  error?: string
}

export interface BgPushArchivePartResponse {
  ok: boolean
  complete?: boolean
  intent?: ArchiveTransferIntent
  progress?: PendingArchiveSummary
  pending?: PendingArchiveSummary | null
  zipBase64?: string
  downloadToken?: string
  totalChunks?: number
  totalBytes?: number
  injectResult?: BgArchiveInjectResult
  error?: string
}

export interface BgPendingArchiveResponse {
  ok: boolean
  pending: PendingArchiveSummary | null
  error?: string
}

export interface BgReadCompletedArchiveChunkResponse {
  ok: boolean
  dataBase64?: string
  chunkIndex?: number
  totalChunks?: number
  error?: string
}

export type SidepanelEvent = {
  type: 'sp:pendingArchiveUpdated'
  pending: PendingArchiveSummary | null
}

export type ContentRequest =
  | {
      type: 'cs:injectFiles'
      files: SerializedInjectFile[]
      sourceLabel?: string
    }
  | ({
      type: 'cs:injectFileChunk'
    } & SerializedInjectChunk)
  | { type: 'cs:triggerClipboardAsFile'; customName?: string; restoreMode?: RestoreMode }
  | { type: 'cs:settingsUpdated'; settings: ExtensionSettings }
  | { type: 'cs:ping' }

export interface ContentInjectResponse {
  ok: boolean
  siteId?: string
  strategy?: string
  injectedCount?: number
  failedCount?: number
  accepted?: boolean
  error?: string
}
