import { OVERLAY_HOST_ID } from './delivery'

export interface PillAction {
  label: string
  primary?: boolean
  onClick: () => void
}

const OVERLAY_CSS = `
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
  background: #007aff;
  border-color: #0a84ff;
  color: #ffffff;
}
.bc-btn[data-primary="1"]:hover { background: #0071e3; }
.bc-close {
  background: transparent;
  border: none;
  color: rgba(245, 245, 247, 0.65);
  cursor: pointer;
  font-size: 14px;
  padding: 2px 6px;
}
.bc-close:hover { color: #ffffff; }
`

function el(tag: string, attrs: Record<string, string> = {}, text?: string): HTMLElement {
  const node = document.createElement(tag)
  for (const [k, v] of Object.entries(attrs)) {
    node.setAttribute(k, v)
  }
  if (text !== undefined) node.textContent = text
  return node
}

/**
 * Zero-persistent-DOM overlay manager: mounts a closed ShadowRoot only while
 * a Toast or Paste Action Pill is visible, and tears it down immediately after.
 */
export class LazyOverlay {
  private host: HTMLDivElement | null = null
  private shadow: ShadowRoot | null = null
  private toastEl: HTMLElement | null = null
  private pillEl: HTMLElement | null = null
  private toastTimer: ReturnType<typeof setTimeout> | null = null
  private pillTimer: ReturnType<typeof setTimeout> | null = null
  private toastOnDismiss: (() => void) | null = null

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

  public showToast(
    message: string,
    kind: 'info' | 'success' | 'error' = 'info',
    durationMs = 2800,
    action?: PillAction | PillAction[],
    onDismiss?: () => void
  ): void {
    const shadow = this.ensureMounted()
    if (this.toastTimer) {
      clearTimeout(this.toastTimer)
      this.toastTimer = null
    }
    if (this.toastEl) {
      this.toastEl.remove()
      this.toastEl = null
    }
    if (this.toastOnDismiss) {
      const prevDismiss = this.toastOnDismiss
      this.toastOnDismiss = null
      prevDismiss()
    }

    const box = el('div', { class: 'bc-toast', 'data-kind': kind })
    box.appendChild(el('span', {}, message))

    const actions = !action ? [] : Array.isArray(action) ? action : [action]
    for (const act of actions) {
      const btn = el('button', { class: 'bc-btn', type: 'button', 'data-primary': act.primary ? '1' : '0' }, act.label)
      btn.addEventListener('click', () => {
        this.hideToast(false)
        act.onClick()
      })
      box.appendChild(btn)
    }

    if (durationMs <= 0 || kind === 'error') {
      const closeBtn = el('button', { class: 'bc-close', type: 'button', title: '关闭', 'aria-label': '关闭' }, '✕')
      closeBtn.addEventListener('click', () => this.hideToast())
      box.appendChild(closeBtn)
    }

    shadow.appendChild(box)
    this.toastEl = box
    this.toastOnDismiss = onDismiss ?? null

    if (durationMs > 0) {
      this.toastTimer = setTimeout(() => this.hideToast(), durationMs)
    }
  }

  public hideToast(invokeOnDismiss = true): void {
    if (this.toastTimer) {
      clearTimeout(this.toastTimer)
      this.toastTimer = null
    }
    if (this.toastEl) {
      this.toastEl.remove()
      this.toastEl = null
    }
    const dismiss = this.toastOnDismiss
    this.toastOnDismiss = null
    this.maybeUnmount()
    if (invokeOnDismiss && dismiss) {
      dismiss()
    }
  }

  public showActionPill(summary: string, actions: PillAction[], durationMs = 12_000): void {
    const shadow = this.ensureMounted()
    if (this.pillTimer) clearTimeout(this.pillTimer)
    if (this.pillEl) this.pillEl.remove()

    const pill = el('div', { class: 'bc-pill' })
    pill.appendChild(el('span', { class: 'bc-pill-text' }, summary))

    for (const act of actions) {
      const btn = el('button', { class: 'bc-btn', type: 'button', 'data-primary': act.primary ? '1' : '0' }, act.label)
      btn.addEventListener('click', () => {
        this.hideActionPill()
        act.onClick()
      })
      pill.appendChild(btn)
    }

    const closeBtn = el('button', { class: 'bc-close', type: 'button', title: '关闭' }, '✕')
    closeBtn.addEventListener('click', () => this.hideActionPill())
    pill.appendChild(closeBtn)

    shadow.appendChild(pill)
    this.pillEl = pill

    this.pillTimer = setTimeout(() => this.hideActionPill(), durationMs)
  }

  public hideActionPill(): void {
    if (this.pillTimer) {
      clearTimeout(this.pillTimer)
      this.pillTimer = null
    }
    if (this.pillEl) {
      this.pillEl.remove()
      this.pillEl = null
    }
    this.maybeUnmount()
  }
}
