import type { ThemeMode } from '../shared/settings'
import { $ } from './dom'

export const prefersDarkMedia =
  typeof window !== 'undefined' && typeof window.matchMedia === 'function'
    ? window.matchMedia('(prefers-color-scheme: dark)')
    : null

export const prefersReducedMotionMedia =
  typeof window !== 'undefined' && typeof window.matchMedia === 'function'
    ? window.matchMedia('(prefers-reduced-motion: reduce)')
    : null

const THEME_CACHE_KEY = 'cliprelay_theme_cache_v1'

interface ViewTransitionLike {
  ready: Promise<void>
  finished: Promise<void>
  skipTransition?: () => void
}

let themeFallbackTimer: ReturnType<typeof setTimeout> | null = null
let activeThemeTransition: ViewTransitionLike | null = null
let themeTransitionSeq = 0

export function resolveEffectiveTheme(mode: ThemeMode): 'light' | 'dark' {
  if (mode === 'light' || mode === 'dark') return mode
  return prefersDarkMedia?.matches ? 'dark' : 'light'
}

export function applyThemeDom(mode: ThemeMode): void {
  const effective = resolveEffectiveTheme(mode)
  document.documentElement.setAttribute('data-theme', effective)
  try {
    localStorage.setItem(THEME_CACHE_KEY, mode)
  } catch {}
  const colorSchemeMeta = document.querySelector<HTMLMetaElement>('meta[name="color-scheme"]')
  if (colorSchemeMeta) {
    colorSchemeMeta.content = mode === 'system' ? 'light dark' : mode
  }
  const themeColorMeta = document.querySelector<HTMLMetaElement>('meta[name="theme-color"]')
  if (themeColorMeta) {
    themeColorMeta.content = effective === 'dark' ? '#1C1C1E' : '#F5F5F7'
  }
  const toggleBtn = document.getElementById('btn-theme-toggle')
  if (toggleBtn) {
    toggleBtn.setAttribute('aria-label', effective === 'dark' ? '切换为浅色外观' : '切换为深色外观')
    toggleBtn.title = effective === 'dark' ? '切换为浅色外观' : '切换为深色外观'
  }
  document.querySelectorAll<HTMLButtonElement>('#theme-segmented .seg-item').forEach((btn) => {
    const active = btn.dataset.themeChoice === mode
    btn.classList.toggle('active', active)
    btn.setAttribute('aria-pressed', active ? 'true' : 'false')
  })
}

export function hydrateCachedTheme(): void {
  // Synchronously hydrate cached theme before first async storage read to eliminate FOUC
  try {
    const cached = localStorage.getItem(THEME_CACHE_KEY)
    if (cached === 'light' || cached === 'dark' || cached === 'system') {
      applyThemeDom(cached)
    } else {
      applyThemeDom('system')
    }
  } catch {
    applyThemeDom('system')
  }
}

export function applyThemeWithTransition(mode: ThemeMode, originEl: HTMLElement | null = null): void {
  const prevEffective = document.documentElement.getAttribute('data-theme')
  const nextEffective = resolveEffectiveTheme(mode)
  const reducedMotion = Boolean(prefersReducedMotionMedia?.matches)

  if (!prevEffective || prevEffective === nextEffective || reducedMotion) {
    applyThemeDom(mode)
    return
  }

  const startVT = (
    document as unknown as {
      startViewTransition?: (cb: () => void) => ViewTransitionLike
    }
  ).startViewTransition

  if (typeof startVT !== 'function') {
    const root = document.documentElement
    root.classList.add('theme-transitioning')
    applyThemeDom(mode)
    if (themeFallbackTimer !== null) clearTimeout(themeFallbackTimer)
    themeFallbackTimer = setTimeout(() => {
      root.classList.remove('theme-transitioning')
      themeFallbackTimer = null
    }, 220)
    return
  }

  if (activeThemeTransition) {
    try {
      activeThemeTransition.skipTransition?.()
    } catch {}
    activeThemeTransition = null
  }

  const root = document.documentElement
  const seq = ++themeTransitionSeq
  const useReveal = Boolean(originEl)
  let cx = window.innerWidth / 2
  let cy = 0
  if (originEl) {
    const rect = originEl.getBoundingClientRect()
    cx = rect.left + rect.width / 2
    cy = rect.top + rect.height / 2
  }
  const endRadius = Math.hypot(Math.max(cx, window.innerWidth - cx), Math.max(cy, window.innerHeight - cy))

  root.classList.toggle('theme-reveal', useReveal)
  let vt: ViewTransitionLike
  try {
    vt = startVT.call(document, () => {
      applyThemeDom(mode)
    })
  } catch {
    root.classList.remove('theme-reveal')
    applyThemeDom(mode)
    return
  }

  activeThemeTransition = vt
  if (useReveal) {
    vt.ready
      .then(() => {
        if (seq !== themeTransitionSeq) return
        root.animate(
          {
            clipPath: [`circle(0px at ${cx}px ${cy}px)`, `circle(${endRadius}px at ${cx}px ${cy}px)`]
          },
          {
            duration: 340,
            easing: 'cubic-bezier(0.22, 1, 0.36, 1)',
            pseudoElement: '::view-transition-new(root)'
          }
        )
      })
      .catch(() => {})
  }
  vt.finished
    .catch(() => {})
    .finally(() => {
      if (seq === themeTransitionSeq) {
        root.classList.remove('theme-reveal')
        if (activeThemeTransition === vt) activeThemeTransition = null
      }
    })
}

export interface ThemeEventDeps {
  getThemeMode: () => ThemeMode
  persistThemeMode: (mode: ThemeMode, originEl?: HTMLElement | null) => Promise<void>
}

export function bindThemeEvents(deps: ThemeEventDeps): void {
  // macOS Light / Dark / Auto theme controls with View Transitions (Style A circular reveal + crossfade)
  const themeToggleBtn = $('btn-theme-toggle')
  themeToggleBtn.addEventListener('click', () => {
    const currentEffective = resolveEffectiveTheme(deps.getThemeMode())
    const targetEffective: 'light' | 'dark' = currentEffective === 'dark' ? 'light' : 'dark'
    const systemEffective: 'light' | 'dark' = prefersDarkMedia?.matches ? 'dark' : 'light'
    const nextMode: ThemeMode = targetEffective === systemEffective ? 'system' : targetEffective
    void deps.persistThemeMode(nextMode, themeToggleBtn)
  })
  document.querySelectorAll<HTMLButtonElement>('#theme-segmented .seg-item').forEach((btn) => {
    btn.addEventListener('click', () => {
      const choice = btn.dataset.themeChoice
      const nextMode: ThemeMode = choice === 'light' || choice === 'dark' ? choice : 'system'
      void deps.persistThemeMode(nextMode, null)
    })
  })
  prefersDarkMedia?.addEventListener?.('change', () => {
    if (deps.getThemeMode() === 'system') applyThemeWithTransition('system', null)
  })
}
