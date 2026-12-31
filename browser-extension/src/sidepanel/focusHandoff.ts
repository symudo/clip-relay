export interface FocusableElementLike {
  isConnected?: boolean
  hidden?: boolean
  disabled?: boolean
  classList?: {
    contains(token: string): boolean
  }
  closest?(selector: string): unknown
  focus(options?: FocusOptions): void
}

export interface FocusContainerLike {
  contains?(node: unknown): boolean
}

function isHiddenByComputedStyle(el: FocusableElementLike): boolean {
  if (typeof Element === 'undefined' || typeof globalThis.getComputedStyle !== 'function') {
    return false
  }
  if (!(el instanceof Element)) {
    return false
  }
  const style = globalThis.getComputedStyle(el)
  return style.display === 'none' || style.visibility === 'hidden'
}

export function isFocusableCandidate(el: FocusableElementLike | null | undefined): el is FocusableElementLike {
  if (!el) return false
  if (el.isConnected === false) return false
  if (el.hidden === true) return false
  if (el.disabled === true) return false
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
