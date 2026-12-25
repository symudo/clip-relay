import { SUPPORTED_TEXT_EXTS } from '../../../protocol/ts/fileNaming'
import { storageGet, storageSet } from './browserApi'

export type RestoreMode = 'zip' | 'hybrid_md'
export type UploadMode = 'auto' | 'paste' | 'input' | 'drop'

export const SETTINGS_STORAGE_KEY = 'cliprelay_ext_settings_v1'

export interface ExtensionSettings {
  restoreMode: RestoreMode
  uploadMode: UploadMode
  autoInterceptLongText: boolean
  longTextThreshold: number
  autoInterceptBlockClip: boolean
  smartFileName: boolean
  defaultTextExt: string
  excludeSensitiveByDefault: boolean
  skipBinaryPlaceholders: boolean
  lastStrategyBySite: Record<string, 'paste' | 'input' | 'drop'>
}

export const DEFAULT_SETTINGS: ExtensionSettings = {
  restoreMode: 'zip',
  uploadMode: 'auto',
  autoInterceptLongText: true,
  longTextThreshold: 4000,
  autoInterceptBlockClip: false,
  smartFileName: true,
  defaultTextExt: '.txt',
  excludeSensitiveByDefault: true,
  skipBinaryPlaceholders: true,
  lastStrategyBySite: {}
}

export function sanitizeSettings(raw: unknown): ExtensionSettings {
  const src = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {}
  const restoreMode: RestoreMode = src.restoreMode === 'hybrid_md' ? 'hybrid_md' : 'zip'
  const uploadMode: UploadMode =
    src.uploadMode === 'paste' || src.uploadMode === 'input' || src.uploadMode === 'drop' ? src.uploadMode : 'auto'
  const thresholdNum = Number(src.longTextThreshold)
  const longTextThreshold = Number.isFinite(thresholdNum)
    ? Math.max(200, Math.min(200_000, Math.round(thresholdNum)))
    : DEFAULT_SETTINGS.longTextThreshold
  const defaultTextExt =
    typeof src.defaultTextExt === 'string' && (SUPPORTED_TEXT_EXTS as readonly string[]).includes(src.defaultTextExt)
      ? src.defaultTextExt
      : '.txt'

  const lastStrategyBySite: Record<string, 'paste' | 'input' | 'drop'> = {}
  if (src.lastStrategyBySite && typeof src.lastStrategyBySite === 'object') {
    for (const [k, v] of Object.entries(src.lastStrategyBySite as Record<string, unknown>)) {
      if (v === 'paste' || v === 'input' || v === 'drop') {
        lastStrategyBySite[k] = v
      }
    }
  }

  return {
    restoreMode,
    uploadMode,
    autoInterceptLongText:
      typeof src.autoInterceptLongText === 'boolean'
        ? src.autoInterceptLongText
        : DEFAULT_SETTINGS.autoInterceptLongText,
    longTextThreshold,
    autoInterceptBlockClip:
      typeof src.autoInterceptBlockClip === 'boolean'
        ? src.autoInterceptBlockClip
        : DEFAULT_SETTINGS.autoInterceptBlockClip,
    smartFileName: typeof src.smartFileName === 'boolean' ? src.smartFileName : DEFAULT_SETTINGS.smartFileName,
    defaultTextExt,
    excludeSensitiveByDefault:
      typeof src.excludeSensitiveByDefault === 'boolean'
        ? src.excludeSensitiveByDefault
        : DEFAULT_SETTINGS.excludeSensitiveByDefault,
    skipBinaryPlaceholders:
      typeof src.skipBinaryPlaceholders === 'boolean'
        ? src.skipBinaryPlaceholders
        : DEFAULT_SETTINGS.skipBinaryPlaceholders,
    lastStrategyBySite
  }
}

export async function loadSettings(): Promise<ExtensionSettings> {
  const stored = await storageGet<unknown>(SETTINGS_STORAGE_KEY)
  return sanitizeSettings(stored)
}

export async function saveSettings(patch: Partial<ExtensionSettings>): Promise<ExtensionSettings> {
  const current = await loadSettings()
  const merged = sanitizeSettings({ ...current, ...patch })
  await storageSet(SETTINGS_STORAGE_KEY, merged)
  return merged
}
