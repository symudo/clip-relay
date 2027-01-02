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

export interface NativeDbItemSummary {
  id: string
  kind: 'archive' | 'code' | 'image' | 'file' | 'text'
  title: string
  mime: string
  raw_size: number
  file_count: number
  media_count: number
  estimated_tokens?: number
  plain_text_secret_excluded?: boolean
  pinned: boolean
  created_at: number
  updated_at: number
  preview_text: string
  blob_sha256: string
  tags?: string[]
}

export interface NativeDbStats {
  total_items: number
  pinned_items: number
  total_raw_bytes: number
  total_stored_bytes: number
}

export type NativeBridgeErrorCode = 'host_not_found' | 'browser_unsupported' | 'timeout' | 'disconnected' | 'unknown'

export interface NativeBridgeStatus {
  connected: boolean
  version?: string
  dbPath?: string
  dbExists?: boolean
  extensionId?: string
  error?: string
  errorCode?: NativeBridgeErrorCode
  diagnosticDetail?: string
}

export interface BgNativeListResponse {
  ok: boolean
  connected: boolean
  dbPath?: string
  items: NativeDbItemSummary[]
  stats?: NativeDbStats
  totalMatched?: number
  hasMore?: boolean
  nextOffset?: number
  error?: string
}

export interface BgNativeExportResponse {
  ok: boolean
  intent: 'inject' | 'workbench'
  archiveName?: string
  isPlainText?: boolean
  text?: string
  zipBase64?: string
  downloadToken?: string
  totalChunks?: number
  totalBytes?: number
  blockedBySecretScan?: boolean
  injectResult?: BgArchiveInjectResult
  error?: string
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
  | { type: 'bg:nativeStatus' }
  | {
      type: 'bg:nativeListItems'
      kind?: string
      query?: string
      offset?: number
      limit?: number
      includeStats?: boolean
    }
  | {
      type: 'bg:nativeExportItems'
      itemIds: string[]
      intent: 'inject' | 'workbench'
      restoreMode?: RestoreMode
      redactSecrets?: boolean
      tabId?: number
    }
  | { type: 'bg:getExtensionId' }
  | { type: 'bg:getSettings' }
  | { type: 'bg:saveSettings'; patch: Partial<ExtensionSettings> }
  | { type: 'bg:broadcastSettings'; settings: ExtensionSettings }
  | { type: 'bg:getActiveTabInfo'; windowId?: number }
  | { type: 'bg:openSidePanel' }

export interface BgArchiveInjectResult {
  ok: boolean
  siteId?: string
  strategy?: string
  injectedCount?: number
  failedCount?: number
  summary?: string
  totalBytes?: number
  attachmentCount?: number
  blockedBySecretScan?: boolean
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

export type ActiveTabStatusState = 'ready' | 'warning' | 'restricted' | 'idle'

export interface ActiveTabStatus {
  state: ActiveTabStatusState
  label: string
  detail: string
  siteId?: string
  tabId?: number
  windowId?: number
}

export interface BgActiveTabInfoResponse {
  ok: boolean
  status: ActiveTabStatus
  tab?: { id?: number; windowId?: number; url?: string; pendingUrl?: string; title?: string } | null
}

export interface BgOpenSidePanelResponse {
  ok: boolean
  error?: string
}

export function shouldApplyActiveTabStatusEvent(
  eventWindowId: number | undefined,
  sidepanelWindowId: number | undefined
): boolean {
  if (
    typeof sidepanelWindowId === 'number' &&
    sidepanelWindowId >= 0 &&
    typeof eventWindowId === 'number' &&
    eventWindowId >= 0
  ) {
    return eventWindowId === sidepanelWindowId
  }
  return true
}

export type SidepanelEvent =
  | {
      type: 'sp:pendingArchiveUpdated'
      pending: PendingArchiveSummary | null
    }
  | {
      type: 'sp:nativeDbChanged'
      dbPath: string
      revision: number
    }
  | {
      type: 'sp:nativePushResult'
      ok: boolean
      summary: string
    }
  | {
      type: 'sp:activeTabChanged'
      status: ActiveTabStatus
      windowId?: number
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
