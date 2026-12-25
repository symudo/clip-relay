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
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "PingFang SC", "Microsoft YaHei", sans-serif;
}
.bc-toast {
  position: fixed;
  bottom: 24px;
  right: 24px;
  max-width: 420px;
  pointer-events: auto;
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 10px 14px;
  border-radius: 12px;
  background: rgba(20, 23, 30, 0.94);
  color: #f3f5f8;
  font-size: 13px;
  line-height: 1.45;
  box-shadow: 0 10px 30px rgba(0, 0, 0, 0.28);
  border: 1px solid rgba(255, 255, 255, 0.12);
  backdrop-filter: blur(10px);
}
.bc-toast[data-kind="success"] { border-color: rgba(16, 185, 129, 0.5); }
.bc-toast[data-kind="error"] { border-color: rgba(239, 68, 68, 0.55); }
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
  padding: 10px 14px;
  border-radius: 999px;
  background: rgba(17, 21, 29, 0.95);
  color: #f8fafc;
  font-size: 13px;
  box-shadow: 0 12px 34px rgba(0, 0, 0, 0.32);
  border: 1px solid rgba(99, 102, 241, 0.45);
  backdrop-filter: blur(12px);
}
.bc-pill-text {
  font-weight: 500;
  margin-right: 4px;
}
.bc-btn {
  appearance: none;
  border: 1px solid rgba(255, 255, 255, 0.18);
  background: rgba(255, 255, 255, 0.08);
  color: #f8fafc;
  font-size: 12px;
  font-weight: 500;
  padding: 5px 11px;
  border-radius: 999px;
  cursor: pointer;
  transition: background 0.15s ease, transform 0.1s ease;
}
.bc-btn:hover { background: rgba(255, 255, 255, 0.18); }
.bc-btn[data-primary="1"] {
  background: #4f46e5;
  border-color: #6366f1;
  color: #ffffff;
}
.bc-btn[data-primary="1"]:hover { background: #4338ca; }
.bc-close {
  background: transparent;
  border: none;
  color: rgba(248, 250, 252, 0.65);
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
    action?: PillAction
  ): void {
    const shadow = this.ensureMounted()
    if (this.toastTimer) clearTimeout(this.toastTimer)
    if (this.toastEl) this.toastEl.remove()

    const box = el('div', { class: 'bc-toast', 'data-kind': kind })
    box.appendChild(el('span', {}, message))
    if (action) {
      const btn = el(
        'button',
        { class: 'bc-btn', type: 'button', 'data-primary': action.primary ? '1' : '0' },
        action.label
      )
      btn.addEventListener('click', () => {
        this.hideToast()
        action.onClick()
      })
      box.appendChild(btn)
    }
    shadow.appendChild(box)
    this.toastEl = box

    this.toastTimer = setTimeout(() => this.hideToast(), durationMs)
  }

  public hideToast(): void {
    if (this.toastTimer) {
      clearTimeout(this.toastTimer)
      this.toastTimer = null
    }
    if (this.toastEl) {
      this.toastEl.remove()
      this.toastEl = null
    }
    this.maybeUnmount()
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
