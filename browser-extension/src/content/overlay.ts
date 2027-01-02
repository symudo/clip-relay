import { OVERLAY_HOST_ID } from './delivery'

export interface PillAction {
  label: string
  primary?: boolean
  title?: string
  ariaKeyShortcuts?: string
  onClick: () => void
  canClick?: () => boolean
}

export const OVERLAY_CSS = `
:host {
  all: initial;
  position: fixed;
  inset: 0;
  pointer-events: none;
  z-index: 2147483647;
  font-family: "SF Pro Text", -apple-system, BlinkMacSystemFont, "Inter", "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif;
}
.bc-toast {
  position: fixed;
  bottom: 24px;
  right: 24px;
  max-width: 420px;
  pointer-events: auto;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 10px;
  padding: 10px 14px;
  border-radius: 12px;
  background: rgba(28, 28, 30, 0.92);
  color: #f5f5f7;
  font-size: 13px;
  line-height: 1.45;
  box-shadow: 0 10px 28px rgba(0, 0, 0, 0.28), 0 0 0 1px rgba(255, 255, 255, 0.1);
  backdrop-filter: blur(16px);
}
.bc-toast[data-kind="success"] { box-shadow: 0 10px 28px rgba(0, 0, 0, 0.28), 0 0 0 1px rgba(48, 209, 88, 0.45); }
.bc-toast[data-kind="error"] { box-shadow: 0 10px 28px rgba(0, 0, 0, 0.28), 0 0 0 1px rgba(255, 69, 58, 0.5); }
.bc-pill {
  position: fixed;
  bottom: 24px;
  left: 50%;
  transform: translateX(-50%);
  pointer-events: auto;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
  padding: 9px 14px;
  border-radius: 999px;
  background: rgba(28, 28, 30, 0.92);
  color: #f5f5f7;
  font-size: 13px;
  box-shadow: 0 12px 32px rgba(0, 0, 0, 0.32), 0 0 0 1px rgba(255, 255, 255, 0.12);
  backdrop-filter: blur(16px);
}
.bc-pill-text {
  font-weight: 500;
  margin-right: 4px;
}
.bc-btn {
  appearance: none;
  border: 1px solid rgba(255, 255, 255, 0.16);
  background: rgba(255, 255, 255, 0.08);
  color: #f5f5f7;
  font-size: 12px;
  font-weight: 500;
  padding: 5px 11px;
  border-radius: 999px;
  cursor: pointer;
  transition: background 0.15s ease, transform 0.1s ease;
}
.bc-btn:hover { background: rgba(255, 255, 255, 0.16); }
.bc-btn[data-primary="1"] {
  background: #0062cc;
  border-color: #0062cc;
  color: #ffffff;
}
.bc-btn[data-primary="1"]:hover {
  background: #0052ad;
  border-color: #0052ad;
}
.bc-close {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 24px;
  min-height: 24px;
  background: transparent;
  border: none;
  border-radius: 6px;
  color: rgba(245, 245, 247, 0.8);
  cursor: pointer;
  font-size: 14px;
  line-height: 1;
  padding: 2px 6px;
}
.bc-close:hover { color: #ffffff; }
.bc-btn:focus-visible,
.bc-close:focus-visible {
  outline: 2px solid #ffffff;
  outline-offset: 2px;
}
@media (forced-colors: active) {
  .bc-toast,
  .bc-pill,
  .bc-btn,
  .bc-close {
    border: 1px solid CanvasText;
  }
}
`

function el(tag: string, attrs: Record<string, string> = {}, text?: string): HTMLElement {
  const node = document.createElement(tag)
  for (const [k, v] of Object.entries(attrs)) {
    node.setAttribute(k, v)
  }
  if (text !== undefined) node.textContent = text
  return node
}

class DismissTimer {
  private timer: ReturnType<typeof setTimeout> | null = null
  private startedAt: number | null = null
  private remainingMs = 0
  private timed = false
  public hovered = false
  public focused = false

  constructor(private readonly onExpire: () => void) {}

  public configure(durationMs: number): void {
    this.clearTimer()
    if (Number.isFinite(durationMs) && durationMs > 0) {
      this.timed = true
      this.remainingMs = durationMs
      this.scheduleIfActive()
    } else {
      this.timed = false
      this.remainingMs = 0
    }
  }

  public pause(): void {
    if (!this.timed || this.timer === null) return
    clearTimeout(this.timer)
    this.timer = null
    if (this.startedAt !== null) {
      const elapsed = Math.max(0, Date.now() - this.startedAt)
      this.remainingMs = Math.max(0, this.remainingMs - elapsed)
      this.startedAt = null
    }
  }

  public resume(): void {
    if (!this.timed || this.hovered || this.focused) return
    if (this.remainingMs <= 0) {
      this.onExpire()
      return
    }
    this.scheduleIfActive()
  }

  public reset(): void {
    this.clearTimer()
    this.remainingMs = 0
    this.timed = false
    this.hovered = false
    this.focused = false
  }

  private clearTimer(): void {
    if (this.timer !== null) {
      clearTimeout(this.timer)
      this.timer = null
    }
    this.startedAt = null
  }

  private scheduleIfActive(): void {
    if (!this.timed || this.hovered || this.focused || this.timer !== null) return
    this.startedAt = Date.now()
    this.timer = setTimeout(() => {
      this.timer = null
      this.startedAt = null
      this.remainingMs = 0
      this.onExpire()
    }, this.remainingMs)
  }
}

/**
 * Zero-persistent-DOM overlay manager: mounts a closed ShadowRoot only while
 * a Toast or Paste Action Pill is visible, and tears it down immediately after.
 */
export class LazyOverlay {
  private host: HTMLDivElement | null = null
  private shadow: ShadowRoot | null = null
  private toastEl: HTMLElement | null = null
  private toastTextEl: HTMLElement | null = null
  private toastActionBtns: HTMLElement[] = []
  private toastCloseBtn: HTMLElement | null = null
  private pillEl: HTMLElement | null = null
  private readonly toastTimer = new DismissTimer(() => this.hideToast())
  private readonly pillTimer = new DismissTimer(() => this.hideActionPill())
  private toastOnDismiss: (() => void) | null = null
  private toastSticky = false
  private pillSticky = false
  private documentEscapeBound = false

  private readonly onDocumentKeyDown = (e: Event): void => {
    const keyEvent = e as KeyboardEvent
    if (keyEvent.key !== 'Escape') return
    if (keyEvent.defaultPrevented || keyEvent.isComposing || keyEvent.keyCode === 229) return
    if (keyEvent.altKey || keyEvent.ctrlKey || keyEvent.metaKey || keyEvent.shiftKey) return
    if (this.toastEl && this.toastSticky) {
      this.hideToast()
    } else if (this.pillEl && this.pillSticky) {
      this.hideActionPill()
    }
  }

  private syncDocumentEscapeListener(): void {
    const shouldBind = Boolean((this.toastEl && this.toastSticky) || (this.pillEl && this.pillSticky))
    if (shouldBind && !this.documentEscapeBound) {
      document.addEventListener?.('keydown', this.onDocumentKeyDown)
      this.documentEscapeBound = true
    } else if (!shouldBind && this.documentEscapeBound) {
      document.removeEventListener?.('keydown', this.onDocumentKeyDown)
      this.documentEscapeBound = false
    }
  }

  private ensureMounted(): ShadowRoot {
    if (this.host?.isConnected && this.shadow) return this.shadow
    const existing = document.getElementById(OVERLAY_HOST_ID)
    if (existing) existing.remove()

    const host = document.createElement('div')
    host.id = OVERLAY_HOST_ID
    const shadow = host.attachShadow({ mode: 'closed' })

    try {
      if ('adoptedStyleSheets' in shadow && typeof CSSStyleSheet === 'function') {
        const sheet = new CSSStyleSheet()
        sheet.replaceSync(OVERLAY_CSS)
        shadow.adoptedStyleSheets = [sheet]
      } else {
        throw new Error('fallback')
      }
    } catch {
      const style = document.createElement('style')
      style.textContent = OVERLAY_CSS
      shadow.appendChild(style)
    }

    ;(document.body || document.documentElement).appendChild(host)
    this.host = host
    this.shadow = shadow
    return shadow
  }

  private maybeUnmount(): void {
    if (!this.toastEl && !this.pillEl && this.host) {
      this.host.remove()
      this.host = null
      this.shadow = null
    }
  }

  private bindInteractiveControls(container: HTMLElement, timer: DismissTimer, onEscape: () => void): void {
    container.addEventListener('mouseenter', () => {
      timer.hovered = true
      timer.pause()
    })
    container.addEventListener('mouseleave', () => {
      timer.hovered = false
      timer.resume()
    })
    container.addEventListener('focusin', () => {
      timer.focused = true
      timer.pause()
    })
    container.addEventListener('focusout', (e: Event) => {
      const nextTarget = (e as FocusEvent).relatedTarget as Node | null
      if (nextTarget && container.contains(nextTarget)) return
      timer.focused = false
      timer.resume()
    })
    container.addEventListener('keydown', (e: Event) => {
      const keyEvent = e as KeyboardEvent
      if (keyEvent.key === 'Escape') {
        keyEvent.preventDefault()
        keyEvent.stopPropagation()
        onEscape()
      }
    })
  }

  public showToast(
    message: string,
    kind: 'info' | 'success' | 'error' = 'info',
    durationMs = 2800,
    action?: PillAction | PillAction[],
    onDismiss?: () => void
  ): void {
    const shadow = this.ensureMounted()

    if (this.toastOnDismiss) {
      const prevDismiss = this.toastOnDismiss
      this.toastOnDismiss = null
      prevDismiss()
    }

    const isError = kind === 'error'
    const role = isError ? 'alert' : 'status'
    const ariaLive = isError ? 'assertive' : 'polite'

    if (this.toastEl && (this.toastEl.getAttribute('data-kind') === 'error') !== isError) {
      this.toastEl.remove()
      this.toastEl = null
      this.toastTextEl = null
      this.toastActionBtns = []
      this.toastCloseBtn = null
      this.toastTimer.hovered = false
      this.toastTimer.focused = false
    }

    if (!this.toastEl || !this.toastTextEl) {
      const box = el('div', {
        class: 'bc-toast',
        role,
        'aria-live': ariaLive,
        'aria-atomic': 'true',
        'data-kind': kind
      })
      const textSpan = el('span', { class: 'bc-toast-text' })
      box.appendChild(textSpan)
      this.bindInteractiveControls(box, this.toastTimer, () => this.hideToast())
      shadow.appendChild(box)
      this.toastEl = box
      this.toastTextEl = textSpan
      textSpan.textContent = message
    } else {
      this.toastEl.setAttribute('data-kind', kind)
      this.toastEl.setAttribute('role', role)
      this.toastEl.setAttribute('aria-live', ariaLive)
      this.toastTextEl.textContent = message
      let removedControl = false
      for (const btn of this.toastActionBtns) {
        btn.remove()
        removedControl = true
      }
      this.toastActionBtns = []
      if (this.toastCloseBtn) {
        this.toastCloseBtn.remove()
        this.toastCloseBtn = null
        removedControl = true
      }
      if (removedControl) {
        // If focus was on a removed button, sync focused state so the new timer isn't stuck paused
        const active = this.shadow?.activeElement ?? null
        if (!active || !this.toastEl.contains(active)) {
          this.toastTimer.focused = false
        }
      }
    }

    const actions = !action ? [] : Array.isArray(action) ? action : [action]
    for (const act of actions) {
      const attrs: Record<string, string> = {
        class: 'bc-btn',
        type: 'button',
        'data-primary': act.primary ? '1' : '0'
      }
      if (act.title) attrs.title = act.title
      if (act.ariaKeyShortcuts) attrs['aria-keyshortcuts'] = act.ariaKeyShortcuts
      const btn = el('button', attrs, act.label)
      btn.addEventListener('click', () => {
        if (act.canClick && !act.canClick()) return
        this.hideToast(false)
        act.onClick()
      })
      this.toastEl.appendChild(btn)
      this.toastActionBtns.push(btn)
    }

    if (durationMs <= 0 || kind === 'error' || actions.length > 0) {
      const closeBtn = el('button', { class: 'bc-close', type: 'button', title: '关闭', 'aria-label': '关闭' })
      closeBtn.appendChild(el('span', { 'aria-hidden': 'true' }, '✕'))
      closeBtn.addEventListener('click', () => this.hideToast())
      this.toastEl.appendChild(closeBtn)
      this.toastCloseBtn = closeBtn
    }

    this.toastOnDismiss = onDismiss ?? null
    this.toastSticky = !(Number.isFinite(durationMs) && durationMs > 0)
    this.toastTimer.configure(durationMs)
    this.syncDocumentEscapeListener()
  }

  public hideToast(invokeOnDismiss = true): void {
    this.toastTimer.reset()
    this.toastSticky = false
    if (this.toastEl) {
      this.toastEl.remove()
      this.toastEl = null
      this.toastTextEl = null
      this.toastActionBtns = []
      this.toastCloseBtn = null
    }
    const dismiss = this.toastOnDismiss
    this.toastOnDismiss = null
    this.syncDocumentEscapeListener()
    this.maybeUnmount()
    if (invokeOnDismiss && dismiss) {
      dismiss()
    }
  }

  public showActionPill(summary: string, actions: PillAction[], durationMs = 0): void {
    const shadow = this.ensureMounted()
    this.pillTimer.reset()
    if (this.pillEl) this.pillEl.remove()

    const pill = el('div', { class: 'bc-pill', role: 'region', 'aria-label': 'ClipRelay 操作提示' })
    pill.appendChild(el('span', { class: 'bc-pill-text', role: 'status', 'aria-live': 'polite' }, summary))

    for (const act of actions) {
      const btn = el('button', { class: 'bc-btn', type: 'button', 'data-primary': act.primary ? '1' : '0' }, act.label)
      btn.addEventListener('click', () => {
        if (act.canClick && !act.canClick()) return
        this.hideActionPill()
        act.onClick()
      })
      pill.appendChild(btn)
    }

    const closeBtn = el('button', { class: 'bc-close', type: 'button', 'aria-label': '关闭提示', title: '关闭提示' })
    closeBtn.appendChild(el('span', { 'aria-hidden': 'true' }, '✕'))
    closeBtn.addEventListener('click', () => this.hideActionPill())
    pill.appendChild(closeBtn)

    this.bindInteractiveControls(pill, this.pillTimer, () => this.hideActionPill())

    shadow.appendChild(pill)
    this.pillEl = pill

    this.pillSticky = !(Number.isFinite(durationMs) && durationMs > 0)
    this.pillTimer.configure(durationMs)
    this.syncDocumentEscapeListener()
  }

  public hideActionPill(): void {
    this.pillTimer.reset()
    this.pillSticky = false
    if (this.pillEl) {
      this.pillEl.remove()
      this.pillEl = null
    }
    this.syncDocumentEscapeListener()
    this.maybeUnmount()
  }
}
