export interface FocusableElementLike {
  isConnected?: boolean
  hidden?: boolean
  disabled?: boolean
  parentElement?: FocusableElementLike | null
  classList?: {
    contains(token: string): boolean
  }
  getAttribute?(name: string): string | null
  closest?(selector: string): unknown
  focus(options?: FocusOptions): void
}

export interface FocusContainerLike {
  contains?(node: unknown): boolean
}

function isHiddenByComputedStyle(el: FocusableElementLike): boolean {
  if (typeof globalThis.getComputedStyle !== 'function') {
    return false
  }
  const hasDomElement = typeof Element !== 'undefined'
  let current: unknown = el
  while (current && typeof current === 'object') {
    if (hasDomElement && !(current instanceof Element)) {
      break
    }
    const style = globalThis.getComputedStyle(current as Element)
    if (style.display === 'none' || style.visibility === 'hidden') {
      return true
    }
    current = 'parentElement' in current ? (current as { parentElement?: unknown }).parentElement : null
  }
  return false
}

export function isFocusableCandidate(el: FocusableElementLike | null | undefined): el is FocusableElementLike {
  if (!el) return false
  if (el.isConnected === false) return false
  if (el.hidden === true) return false
  if (el.disabled === true) return false
  if (typeof el.getAttribute === 'function' && el.getAttribute('aria-disabled') === 'true') return false
  if (el.classList?.contains('hidden')) return false
  if (typeof el.closest === 'function' && el.closest('.hidden, [hidden]') !== null) return false
  if (isHiddenByComputedStyle(el)) return false
  return true
}

export function focusFirstVisible(
  candidates: readonly (FocusableElementLike | null | undefined)[]
): FocusableElementLike | null {
  for (const candidate of candidates) {
    if (!isFocusableCandidate(candidate)) continue
    candidate.focus()
    return candidate
  }
  return null
}

export function restoreFocusIfContained(
  container: FocusContainerLike | null | undefined,
  candidates: readonly (FocusableElementLike | null | undefined)[],
  activeElement: unknown = typeof document !== 'undefined' ? document.activeElement : null
): FocusableElementLike | null {
  if (!container || !activeElement) return null
  const isContained =
    container === activeElement || (typeof container.contains === 'function' && container.contains(activeElement))
  if (!isContained) return null
  return focusFirstVisible(candidates)
}
