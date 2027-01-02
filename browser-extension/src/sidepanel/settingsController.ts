import { extApi, sendRuntimeMessage } from '../shared/browserApi'
import {
  DEFAULT_SETTINGS,
  type ExtensionSettings,
  loadSettings,
  type RestoreMode,
  SETTINGS_STORAGE_KEY,
  sanitizeSettings,
  saveSettings,
  type UploadMode
} from '../shared/settings'
import { $, setStatus } from './dom'
import { applyThemeDom, applyThemeWithTransition, resolveEffectiveTheme } from './themeController'

export interface SettingsControllerDeps {
  isDemoMode: boolean
  onWorkbenchSummarySync: () => void
}

export interface SettingsPersistUiOpts {
  animateTheme?: boolean
  themeOrigin?: HTMLElement | null
}

export interface SettingsController {
  getSettings: () => ExtensionSettings
  getMaxAttachmentBytes: () => number
  syncAttachmentLimitUi: () => void
  syncModeUi: (animateTheme?: boolean, themeOrigin?: HTMLElement | null) => void
  applySettingsToControls: (animateTheme?: boolean, themeOrigin?: HTMLElement | null) => void
  syncSettingsToUi: () => Promise<void>
  persistSettings: (patch: Partial<ExtensionSettings>, uiOpts?: SettingsPersistUiOpts) => Promise<void>
  bindEvents: () => void
}

interface SettingsState {
  settings: ExtensionSettings
  settingsSaveQueue: Promise<void>
  pendingSettingsSaves: number
}

export function setSwitchChecked(id: string, checked: boolean): void {
  const el = $<HTMLInputElement>(id)
  el.checked = checked
  el.setAttribute('aria-checked', checked ? 'true' : 'false')
}

function getMaxAttachmentBytesFor(settings: ExtensionSettings): number {
  return settings.maxAttachmentSizeMb > 0 ? settings.maxAttachmentSizeMb * 1024 * 1024 : 0
}

function syncAttachmentLimitUi(settings: ExtensionSettings): void {
  const input = document.getElementById('set-max-attachment-mb') as HTMLInputElement | null
  if (input && document.activeElement !== input) {
    input.value = String(settings.maxAttachmentSizeMb)
  }
  document.querySelectorAll<HTMLButtonElement>('#attachment-limit-presets .preset-pill').forEach((btn) => {
    const val = Number(btn.dataset.limitMb)
    const active = val === settings.maxAttachmentSizeMb
    btn.classList.toggle('active', active)
    btn.setAttribute('aria-pressed', active ? 'true' : 'false')
  })
}

function syncModeUi(
  settings: ExtensionSettings,
  onWorkbenchSummarySync: () => void,
  animateTheme = false,
  themeOrigin: HTMLElement | null = null
): void {
  document.querySelectorAll<HTMLButtonElement>('#mode-segmented .seg-item').forEach((btn) => {
    const active = btn.dataset.mode === settings.restoreMode
    btn.classList.toggle('active', active)
    btn.setAttribute('aria-pressed', active ? 'true' : 'false')
  })
  syncAttachmentLimitUi(settings)
  if (animateTheme) {
    applyThemeWithTransition(settings.themeMode, themeOrigin)
  } else {
    applyThemeDom(settings.themeMode)
  }
  onWorkbenchSummarySync()
}

function applySettingsToControls(
  settings: ExtensionSettings,
  onWorkbenchSummarySync: () => void,
  animateTheme = false,
  themeOrigin: HTMLElement | null = null
): void {
  syncModeUi(settings, onWorkbenchSummarySync, animateTheme, themeOrigin)
  $<HTMLSelectElement>('set-upload-mode').value = settings.uploadMode
  setSwitchChecked('set-auto-long', settings.autoInterceptLongText)
  const thresholdInput = $<HTMLInputElement>('set-threshold')
  if (document.activeElement !== thresholdInput) {
    thresholdInput.value = String(settings.longTextThreshold)
  }
  setSwitchChecked('set-auto-bc', settings.autoInterceptBlockClip)
  setSwitchChecked('set-persistent-action-toasts', settings.persistentActionToasts)
  setSwitchChecked('set-smart-name', settings.smartFileName)
  setSwitchChecked('set-exclude-sensitive', settings.excludeSensitiveByDefault)
  setSwitchChecked('set-skip-binary', settings.skipBinaryPlaceholders)
  $<HTMLSelectElement>('text-ext-select').value = settings.defaultTextExt
}

function bindSettingsEvents(
  state: SettingsState,
  deps: SettingsControllerDeps,
  persistSettings: (patch: Partial<ExtensionSettings>, uiOpts?: SettingsPersistUiOpts) => Promise<void>
): void {
  document.querySelectorAll<HTMLButtonElement>('#mode-segmented .seg-item').forEach((btn) => {
    btn.addEventListener('click', () => {
      const mode: RestoreMode = btn.dataset.mode === 'hybrid_md' ? 'hybrid_md' : 'zip'
      void persistSettings({ restoreMode: mode })
    })
  })

  extApi?.storage?.onChanged?.addListener?.((changes: Record<string, any>, areaName?: string) => {
    if (areaName && areaName !== 'local') return
    if (state.pendingSettingsSaves > 0) return
    const next = changes?.[SETTINGS_STORAGE_KEY]?.newValue
    if (next) {
      const parsed = sanitizeSettings(next)
      const themeChanged = resolveEffectiveTheme(parsed.themeMode) !== resolveEffectiveTheme(state.settings.themeMode)
      state.settings = parsed
      applySettingsToControls(state.settings, deps.onWorkbenchSummarySync, themeChanged)
    }
  })

  // Single-attachment size limit presets & custom input (0 = unlimited)
  let limitTimer: ReturnType<typeof setTimeout> | null = null
  const saveLimitNow = () => {
    if (limitTimer !== null) {
      clearTimeout(limitTimer)
      limitTimer = null
    }
    const rawVal = Number($<HTMLInputElement>('set-max-attachment-mb').value)
    if (Number.isFinite(rawVal) && rawVal >= 0) {
      const clamped = Math.max(0, Math.min(500, Math.round(rawVal)))
      void persistSettings({ maxAttachmentSizeMb: clamped })
    }
  }
  $('set-max-attachment-mb').addEventListener('change', saveLimitNow)
  $('set-max-attachment-mb').addEventListener('input', () => {
    if (limitTimer !== null) clearTimeout(limitTimer)
    limitTimer = setTimeout(saveLimitNow, 250)
  })
  document.querySelectorAll<HTMLButtonElement>('#attachment-limit-presets .preset-pill').forEach((btn) => {
    btn.addEventListener('click', () => {
      const val = Number(btn.dataset.limitMb)
      if (Number.isFinite(val) && val >= 0) {
        $<HTMLInputElement>('set-max-attachment-mb').value = String(val)
        void persistSettings({ maxAttachmentSizeMb: val })
      }
    })
  })

  // Tab 2: Settings
  $('set-upload-mode').addEventListener('change', (e) => {
    void persistSettings({ uploadMode: (e.target as HTMLSelectElement).value as UploadMode })
  })
  $('set-auto-long').addEventListener('change', (e) => {
    const el = e.target as HTMLInputElement
    el.setAttribute('aria-checked', el.checked ? 'true' : 'false')
    void persistSettings({ autoInterceptLongText: el.checked })
  })
  let thresholdTimer: ReturnType<typeof setTimeout> | null = null
  const saveThresholdNow = () => {
    if (thresholdTimer !== null) {
      clearTimeout(thresholdTimer)
      thresholdTimer = null
    }
    const val = Number($<HTMLInputElement>('set-threshold').value)
    if (Number.isFinite(val) && val >= 200) {
      void persistSettings({ longTextThreshold: val })
    }
  }
  $('set-threshold').addEventListener('change', saveThresholdNow)
  $('set-threshold').addEventListener('input', () => {
    if (thresholdTimer !== null) clearTimeout(thresholdTimer)
    thresholdTimer = setTimeout(saveThresholdNow, 250)
  })
  $('set-auto-bc').addEventListener('change', (e) => {
    const el = e.target as HTMLInputElement
    el.setAttribute('aria-checked', el.checked ? 'true' : 'false')
    void persistSettings({ autoInterceptBlockClip: el.checked })
  })
  $('set-persistent-action-toasts').addEventListener('change', (e) => {
    const el = e.target as HTMLInputElement
    el.setAttribute('aria-checked', el.checked ? 'true' : 'false')
    void persistSettings({ persistentActionToasts: el.checked })
  })
  $('set-smart-name').addEventListener('change', (e) => {
    const el = e.target as HTMLInputElement
    el.setAttribute('aria-checked', el.checked ? 'true' : 'false')
    void persistSettings({ smartFileName: el.checked })
  })
  $('set-exclude-sensitive').addEventListener('change', (e) => {
    const el = e.target as HTMLInputElement
    el.setAttribute('aria-checked', el.checked ? 'true' : 'false')
    void persistSettings({ excludeSensitiveByDefault: el.checked })
  })
  $('set-skip-binary').addEventListener('change', (e) => {
    const el = e.target as HTMLInputElement
    el.setAttribute('aria-checked', el.checked ? 'true' : 'false')
    void persistSettings({ skipBinaryPlaceholders: el.checked })
  })
  $('text-ext-select').addEventListener('change', (e) => {
    void persistSettings({ defaultTextExt: (e.target as HTMLSelectElement).value })
  })
}

export function createSettingsController(deps: SettingsControllerDeps): SettingsController {
  const state: SettingsState = {
    settings: { ...DEFAULT_SETTINGS },
    settingsSaveQueue: Promise.resolve(),
    pendingSettingsSaves: 0
  }

  async function syncSettingsToUi(): Promise<void> {
    if (!deps.isDemoMode) {
      try {
        // Read directly from extension storage.local (never depends on MV3 service worker wakeup!)
        state.settings = await loadSettings()
      } catch {
        try {
          const res = await sendRuntimeMessage<{ ok: boolean; settings?: ExtensionSettings }>({
            type: 'bg:getSettings'
          })
          if (res?.settings) state.settings = res.settings
        } catch {}
      }
    }
    applySettingsToControls(state.settings, deps.onWorkbenchSummarySync, false)
  }

  async function persistSettings(patch: Partial<ExtensionSettings>, uiOpts: SettingsPersistUiOpts = {}): Promise<void> {
    state.settings = { ...state.settings, ...patch }
    syncModeUi(state.settings, deps.onWorkbenchSummarySync, Boolean(uiOpts.animateTheme), uiOpts.themeOrigin ?? null)
    if (deps.isDemoMode) {
      const modeLabel = state.settings.restoreMode === 'zip' ? '完整目录树 .zip' : '代码 .md + 媒体独立附件'
      setStatus(`设置已保存（默认还原模式：${modeLabel}）`)
      return
    }

    state.pendingSettingsSaves++
    state.settingsSaveQueue = state.settingsSaveQueue.then(async () => {
      try {
        // Persist directly to storage.local so closing the sidepanel immediately never loses changes,
        // and proactively broadcast the fresh snapshot to open tabs for immediate paste consistency.
        state.settings = await saveSettings(patch)
        applySettingsToControls(state.settings, deps.onWorkbenchSummarySync, false)
        void sendRuntimeMessage({ type: 'bg:broadcastSettings', settings: state.settings }).catch(() => {})
        const modeLabel = state.settings.restoreMode === 'zip' ? '完整目录树 .zip' : '代码 .md + 媒体独立附件'
        setStatus(`设置已保存（默认还原模式：${modeLabel}）`)
      } catch (err) {
        setStatus(`❌ 设置保存失败：${err instanceof Error ? err.message : String(err)}`)
      } finally {
        state.pendingSettingsSaves = Math.max(0, state.pendingSettingsSaves - 1)
      }
    })
    await state.settingsSaveQueue
  }

  return {
    getSettings: () => state.settings,
    getMaxAttachmentBytes: () => getMaxAttachmentBytesFor(state.settings),
    syncAttachmentLimitUi: () => syncAttachmentLimitUi(state.settings),
    syncModeUi: (animateTheme = false, themeOrigin = null) =>
      syncModeUi(state.settings, deps.onWorkbenchSummarySync, animateTheme, themeOrigin),
    applySettingsToControls: (animateTheme = false, themeOrigin = null) =>
      applySettingsToControls(state.settings, deps.onWorkbenchSummarySync, animateTheme, themeOrigin),
    syncSettingsToUi,
    persistSettings,
    bindEvents: () => bindSettingsEvents(state, deps, persistSettings)
  }
}
