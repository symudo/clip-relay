import type { ExtensionSettings, RestoreMode } from './settings'

export interface SerializedInjectFile {
  fileName: string
  mimeType: string
  dataBase64: string
}

export type BgRequest =
  | {
      type: 'bg:injectFiles'
      files: SerializedInjectFile[]
      sourceLabel?: string
      tabId?: number
    }
  | { type: 'bg:injectTextAsFile'; text: string; fileName?: string; ext?: string; tabId?: number }
  | { type: 'bg:getSettings' }
  | { type: 'bg:saveSettings'; patch: Partial<ExtensionSettings> }
  | { type: 'bg:getActiveTabInfo' }

export type ContentRequest =
  | {
      type: 'cs:injectFiles'
      files: SerializedInjectFile[]
      sourceLabel?: string
    }
  | { type: 'cs:triggerClipboardAsFile'; customName?: string; restoreMode?: RestoreMode }
  | { type: 'cs:ping' }

export interface ContentInjectResponse {
  ok: boolean
  siteId?: string
  strategy?: string
  injectedCount?: number
  error?: string
}
