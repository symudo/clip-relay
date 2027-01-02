import { SUPPORTED_TEXT_EXTS } from '../../../protocol/ts/fileNaming'
import { isBuiltinTemplateId, type PromptTemplate, sanitizeCustomTemplates } from '../../../protocol/ts/promptTemplates'
import { storageGet, storageSet } from './browserApi'

export type RestoreMode = 'zip' | 'hybrid_md' | 'hybrid_xml'
export type UploadMode = 'auto' | 'paste' | 'input' | 'drop'
export type ThemeMode = 'system' | 'light' | 'dark'
export type DeliveryStrategy = 'paste' | 'input' | 'drop'

export const SETTINGS_STORAGE_KEY = 'cliprelay_ext_settings_v1'
export const SITE_STRATEGY_STORAGE_KEY = 'cliprelay_site_strategy_v1'

export interface ExtensionSettings {
  restoreMode: RestoreMode
  uploadMode: UploadMode
  themeMode: ThemeMode
  maxAttachmentSizeMb: number
  autoInterceptLongText: boolean
  longTextThreshold: number
  autoInterceptBlockClip: boolean
  smartFileName: boolean
  defaultTextExt: string
  excludeSensitiveByDefault: boolean
  skipBinaryPlaceholders: boolean
  activePromptTemplateId: string
  customPromptTemplates: PromptTemplate[]
  lastStrategyBySite: Record<string, DeliveryStrategy>
}

export const DEFAULT_SETTINGS: ExtensionSettings = {
  restoreMode: 'zip',
  uploadMode: 'auto',
  themeMode: 'system',
  maxAttachmentSizeMb: 0,
  autoInterceptLongText: true,
  longTextThreshold: 4000,
  autoInterceptBlockClip: false,
  smartFileName: true,
  defaultTextExt: '.txt',
  excludeSensitiveByDefault: true,
  skipBinaryPlaceholders: true,
  activePromptTemplateId: 'none',
  customPromptTemplates: [],
  lastStrategyBySite: {}
}

export function sanitizeSettings(raw: unknown): ExtensionSettings {
  const src = raw && typeof raw === 'object' ? (raw as Record<string, unknown>) : {}
  const restoreMode: RestoreMode =
    src.restoreMode === 'hybrid_md' || src.restoreMode === 'hybrid_xml' ? src.restoreMode : 'zip'
  const uploadMode: UploadMode =
    src.uploadMode === 'paste' || src.uploadMode === 'input' || src.uploadMode === 'drop' ? src.uploadMode : 'auto'
  const themeMode: ThemeMode = src.themeMode === 'light' || src.themeMode === 'dark' ? src.themeMode : 'system'
  const maxAttNum = Number(src.maxAttachmentSizeMb)
  const maxAttachmentSizeMb = Number.isFinite(maxAttNum)
    ? Math.max(0, Math.min(500, Math.round(maxAttNum)))
    : DEFAULT_SETTINGS.maxAttachmentSizeMb
  const thresholdNum = Number(src.longTextThreshold)
  const longTextThreshold = Number.isFinite(thresholdNum)
    ? Math.max(200, Math.min(200_000, Math.round(thresholdNum)))
    : DEFAULT_SETTINGS.longTextThreshold
  const defaultTextExt =
    typeof src.defaultTextExt === 'string' && (SUPPORTED_TEXT_EXTS as readonly string[]).includes(src.defaultTextExt)
      ? src.defaultTextExt
      : '.txt'

  const customPromptTemplates = sanitizeCustomTemplates(src.customPromptTemplates)
  const rawTemplateId = typeof src.activePromptTemplateId === 'string' ? src.activePromptTemplateId.trim() : ''
  const activePromptTemplateId =
    isBuiltinTemplateId(rawTemplateId) || customPromptTemplates.some((t) => t.id === rawTemplateId)
      ? rawTemplateId
      : DEFAULT_SETTINGS.activePromptTemplateId

  const lastStrategyBySite: Record<string, DeliveryStrategy> = {}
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
    themeMode,
    maxAttachmentSizeMb,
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
    activePromptTemplateId,
    customPromptTemplates,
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

/**
 * Store per-site delivery channel preferences in an isolated storage key so high-frequency
 * content-script updates can never overwrite user-chosen settings (e.g. restoreMode = 'zip').
 */
export async function loadSiteStrategies(): Promise<Record<string, DeliveryStrategy>> {
  const stored = await storageGet<unknown>(SITE_STRATEGY_STORAGE_KEY)
  const out: Record<string, DeliveryStrategy> = {}
  if (stored && typeof stored === 'object') {
    for (const [k, v] of Object.entries(stored as Record<string, unknown>)) {
      if (v === 'paste' || v === 'input' || v === 'drop') out[k] = v
    }
    return out
  }
  const legacy = await loadSettings()
  return { ...legacy.lastStrategyBySite }
}

export async function saveSiteStrategy(siteId: string, strategy: DeliveryStrategy): Promise<void> {
  const current = await loadSiteStrategies()
  if (current[siteId] === strategy) return
  current[siteId] = strategy
  await storageSet(SITE_STRATEGY_STORAGE_KEY, current)
}
