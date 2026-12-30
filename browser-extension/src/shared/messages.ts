import type { ExtensionSettings, RestoreMode } from './settings'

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

export const LAST_BG_ERROR_SESSION_KEY = 'cliprelay_last_bg_error_v1'

export interface PersistedBgError {
  message: string
  tabId?: number
  timestamp: number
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
  | { type: 'bg:getSettings' }
  | { type: 'bg:saveSettings'; patch: Partial<ExtensionSettings> }
  | { type: 'bg:broadcastSettings'; settings: ExtensionSettings }
  | { type: 'bg:getActiveTabInfo' }
  | { type: 'bg:getLastError' }
  | { type: 'bg:clearLastError'; tabId?: number }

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
  | {
      type: 'cs:showToast'
      message: string
      kind?: 'info' | 'success' | 'warning' | 'error'
      durationMs?: number
    }
  | { type: 'cs:settingsUpdated'; settings: ExtensionSettings }
  | { type: 'cs:ping' }

export interface ContentInjectResponse {
  ok: boolean
  confirmation?: 'confirmed' | 'unverified' | 'failed'
  siteId?: string
  strategy?: string
  injectedCount?: number
  failedCount?: number
  accepted?: boolean
  error?: string
}
