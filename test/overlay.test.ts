import * as assert from 'node:assert/strict'
import { afterEach, beforeEach, describe, it } from 'node:test'
import { OVERLAY_HOST_ID } from '../browser-extension/src/content/delivery'
import { LazyOverlay, OVERLAY_CSS } from '../browser-extension/src/content/overlay'

class FakeEvent {
  public defaultPrevented = false
  public propagationStopped = false
  public key?: string
  public relatedTarget: FakeNode | null = null
  public isComposing = false
  public keyCode = 0
  public altKey = false
  public ctrlKey = false
  public metaKey = false
  public shiftKey = false

  constructor(
    public readonly type: string,
    init: {
      key?: string
      relatedTarget?: FakeNode | null
      defaultPrevented?: boolean
      isComposing?: boolean
      keyCode?: number
      altKey?: boolean
      ctrlKey?: boolean
      metaKey?: boolean
      shiftKey?: boolean
    } = {}
  ) {
    this.key = init.key
    this.relatedTarget = init.relatedTarget ?? null
    this.defaultPrevented = init.defaultPrevented ?? false
    this.isComposing = init.isComposing ?? false
    this.keyCode = init.keyCode ?? 0
    this.altKey = init.altKey ?? false
    this.ctrlKey = init.ctrlKey ?? false
    this.metaKey = init.metaKey ?? false
    this.shiftKey = init.shiftKey ?? false
  }

  public preventDefault(): void {
    this.defaultPrevented = true
  }

  public stopPropagation(): void {
    this.propagationStopped = true
  }
}

class FakeNode {
  public readonly tagName: string
  public id = ''
  public parentNode: FakeNode | null = null
  public children: FakeNode[] = []
  public attrs = new Map<string, string>()
  public textContent = ''
  public shadowRootRef: FakeShadowRoot | null = null
  private listeners = new Map<string, Array<(e: FakeEvent) => void>>()

  constructor(tag: string) {
    this.tagName = tag.toUpperCase()
  }

  public get isConnected(): boolean {
    let cur: FakeNode | null = this
    while (cur) {
      if (cur.tagName === 'BODY' || cur.tagName === 'HTML') return true
      cur = cur.parentNode
    }
    return false
  }

  public setAttribute(name: string, value: string): void {
    if (name === 'id') this.id = value
    this.attrs.set(name, value)
  }

  public getAttribute(name: string): string | null {
    return this.attrs.get(name) ?? null
  }

  public appendChild(child: FakeNode): FakeNode {
    if (child.parentNode) child.remove()
    child.parentNode = this
    this.children.push(child)
    return child
  }

  public remove(): void {
    if (!this.parentNode) return
    const idx = this.parentNode.children.indexOf(this)
    if (idx >= 0) this.parentNode.children.splice(idx, 1)
    this.parentNode = null
  }

  public contains(node: FakeNode | null): boolean {
    let cur: FakeNode | null = node
    while (cur) {
      if (cur === this) return true
      cur = cur.parentNode
    }
    return false
  }

  public addEventListener(type: string, listener: (e: FakeEvent) => void): void {
    const list = this.listeners.get(type) ?? []
    list.push(listener)
    this.listeners.set(type, list)
  }

  public dispatchEvent(event: FakeEvent): boolean {
    const list = this.listeners.get(event.type) ?? []
    for (const fn of list) {
      fn(event)
    }
    return !event.defaultPrevented
  }

  public attachShadow(_init: { mode: 'open' | 'closed' }): FakeShadowRoot {
    const sr = new FakeShadowRoot()
    this.shadowRootRef = sr
    return sr
  }

  public findByClass(cls: string): FakeNode | null {
    if ((this.getAttribute('class') ?? '').split(/\s+/).includes(cls)) return this
    for (const child of this.children) {
      const found = child.findByClass(cls)
      if (found) return found
    }
    return null
  }

  public findAllByTag(tag: string): FakeNode[] {
    const out: FakeNode[] = []
    if (this.tagName === tag.toUpperCase()) out.push(this)
    for (const child of this.children) {
      out.push(...child.findAllByTag(tag))
    }
    return out
  }
}

class FakeShadowRoot extends FakeNode {
  public activeElement: FakeNode | null = null

  constructor() {
    super('#SHADOW-ROOT')
  }
}

function installFakeDom(): {
  body: FakeNode
  getShadow: () => FakeShadowRoot | null
  dispatchDocumentEvent: (evt: FakeEvent) => boolean
  getDocumentListenerCount: (type: string) => number
  restore: () => void
} {
  const prevDocument = (globalThis as any).document
  const body = new FakeNode('body')
  const documentElement = new FakeNode('html')
  documentElement.appendChild(body)
  const docListeners = new Map<string, Array<(e: FakeEvent) => void>>()

  const fakeDoc = {
    body,
    documentElement,
    createElement(tag: string) {
      return new FakeNode(tag)
    },
    addEventListener(type: string, listener: (e: FakeEvent) => void) {
      const list = docListeners.get(type) ?? []
      list.push(listener)
      docListeners.set(type, list)
    },
    removeEventListener(type: string, listener: (e: FakeEvent) => void) {
      const list = docListeners.get(type) ?? []
      const idx = list.indexOf(listener)
      if (idx >= 0) list.splice(idx, 1)
    },
    dispatchEvent(event: FakeEvent): boolean {
      const list = [...(docListeners.get(event.type) ?? [])]
      for (const fn of list) fn(event)
      return !event.defaultPrevented
    },
    getElementById(id: string): FakeNode | null {
      const visit = (node: FakeNode): FakeNode | null => {
        if (node.id === id) return node
        for (const c of node.children) {
          const res = visit(c)
          if (res) return res
        }
        return null
      }
      return visit(documentElement)
    }
  }

  ;(globalThis as any).document = fakeDoc

  return {
    body,
    getShadow: () => fakeDoc.getElementById(OVERLAY_HOST_ID)?.shadowRootRef ?? null,
    dispatchDocumentEvent: (evt: FakeEvent) => fakeDoc.dispatchEvent(evt),
    getDocumentListenerCount: (type: string) => (docListeners.get(type) ?? []).length,
    restore: () => {
      ;(globalThis as any).document = prevDocument
    }
  }
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

function hexToRelativeLuminance(hex: string): number {
  const clean = hex.replace('#', '')
  const r = Number.parseInt(clean.slice(0, 2), 16) / 255
  const g = Number.parseInt(clean.slice(2, 4), 16) / 255
  const b = Number.parseInt(clean.slice(4, 6), 16) / 255
  const linearize = (c: number) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4)
  return 0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b)
}

function contrastRatio(hexA: string, hexB: string): number {
  const l1 = hexToRelativeLuminance(hexA)
  const l2 = hexToRelativeLuminance(hexB)
  const lighter = Math.max(l1, l2)
  const darker = Math.min(l1, l2)
  return (lighter + 0.05) / (darker + 0.05)
}

describe('LazyOverlay WCAG 2.2 Accessibility', () => {
  let dom: ReturnType<typeof installFakeDom>

  beforeEach(() => {
    dom = installFakeDom()
  })

  afterEach(() => {
    dom.restore()
  })

  it('sets role="status", aria-live="polite", and aria-atomic="true" on toast container and updates live region in place', async () => {
    const overlay = new LazyOverlay()
    overlay.showToast('已注入 1 个附件', 'success', 120)

    const shadow = dom.getShadow()
    assert.ok(shadow, 'ShadowRoot should be mounted')
    const toast = shadow.findByClass('bc-toast')
    assert.ok(toast, 'Toast container should exist')
    assert.equal(toast.getAttribute('role'), 'status')
    assert.equal(toast.getAttribute('aria-live'), 'polite')
    assert.equal(toast.getAttribute('aria-atomic'), 'true')
    assert.equal(toast.findByClass('bc-toast-text')?.textContent, '已注入 1 个附件')

    // Pause first toast on focus, then fire a second toast
    toast.dispatchEvent(new FakeEvent('focusin'))
    await sleep(160)
    assert.ok(dom.getShadow()?.findByClass('bc-toast'), 'Toast must remain visible while paused on focus')

    overlay.showToast('已更新第二条状态', 'info', 80)
    const updatedToast = dom.getShadow()?.findByClass('bc-toast')
    assert.equal(updatedToast, toast, 'Second toast should reuse the existing live region container')
    assert.equal(updatedToast?.getAttribute('data-kind'), 'info')
    assert.equal(updatedToast?.findByClass('bc-toast-text')?.textContent, '已更新第二条状态')

    // Unfocus -> resumed timer should dismiss cleanly
    toast.dispatchEvent(new FakeEvent('focusout', { relatedTarget: null }))
    await sleep(130)
    assert.equal(dom.getShadow(), null, 'Toast should auto-dismiss and unmount host after focus leaves')
  })

  it('pauses toast auto-dismiss on hover and resumes on mouseleave', async () => {
    const overlay = new LazyOverlay()
    overlay.showToast('悬停暂停测试', 'info', 70)

    const toast = dom.getShadow()?.findByClass('bc-toast')
    assert.ok(toast)

    toast.dispatchEvent(new FakeEvent('mouseenter'))
    await sleep(120)
    assert.ok(dom.getShadow()?.findByClass('bc-toast'), 'Toast must stay visible while hovered')

    toast.dispatchEvent(new FakeEvent('mouseleave'))
    await sleep(120)
    assert.equal(dom.getShadow(), null, 'Toast should dismiss after mouseleave')
  })

  it('supports Escape key dismissal when toast or action pill is focused', () => {
    const overlay = new LazyOverlay()
    overlay.showToast('按 Esc 关闭提示', 'info', 5000)

    const toast = dom.getShadow()?.findByClass('bc-toast')
    assert.ok(toast)
    const escToast = new FakeEvent('keydown', { key: 'Escape' })
    toast.dispatchEvent(escToast)
    assert.equal(escToast.defaultPrevented, true)
    assert.equal(escToast.propagationStopped, true)
    assert.equal(dom.getShadow(), null, 'Toast should dismiss on Escape')

    overlay.showActionPill('检测到 BlockClip 代码', [{ label: '打包 ZIP', primary: true, onClick: () => {} }])
    const pill = dom.getShadow()?.findByClass('bc-pill')
    assert.ok(pill)
    const escPill = new FakeEvent('keydown', { key: 'Escape' })
    pill.dispatchEvent(escPill)
    assert.equal(escPill.defaultPrevented, true)
    assert.equal(escPill.propagationStopped, true)
    assert.equal(dom.getShadow(), null, 'Action pill should dismiss on Escape')
  })

  it('renders action pill persistently by default, gives close button accessible name, and hides decorative glyph', async () => {
    const overlay = new LazyOverlay()
    let clicked = false
    overlay.showActionPill('检测到 BlockClip 代码 (3 个文件)', [
      {
        label: '📦 打包 ZIP',
        primary: true,
        onClick: () => {
          clicked = true
        }
      },
      { label: '📄 单文件 MD', primary: false, onClick: () => {} }
    ])

    // Default action pill should stay persistent until user dismisses it
    await sleep(100)
    const pill = dom.getShadow()?.findByClass('bc-pill')
    assert.ok(pill, 'Action pill should remain visible persistently by default')
    assert.equal(pill.getAttribute('role'), 'region')
    assert.ok((pill.getAttribute('aria-label') ?? '').length > 0)

    const closeBtn = pill.findByClass('bc-close')
    assert.ok(closeBtn, 'Close button should exist')
    assert.equal(closeBtn.getAttribute('aria-label'), '关闭提示')
    assert.equal(closeBtn.textContent, '', 'Close button should not rely on raw text glyph alone')
    assert.equal(closeBtn.children.length, 1)
    assert.equal(closeBtn.children[0].getAttribute('aria-hidden'), 'true')
    assert.equal(closeBtn.children[0].textContent, '✕')

    // Internal focus transitions between pill buttons should keep focus paused for timed pills
    closeBtn.dispatchEvent(new FakeEvent('click'))
    assert.equal(dom.getShadow(), null, 'Close button should dismiss pill and unmount host')
    assert.equal(clicked, false)
  })

  it('pauses timed action pill on focusin and ignores internal focusout between child buttons', async () => {
    const overlay = new LazyOverlay()
    overlay.showActionPill('定时操作条', [{ label: '主操作', primary: true, onClick: () => {} }], 70)

    const pill = dom.getShadow()?.findByClass('bc-pill')
    assert.ok(pill)
    const buttons = pill.findAllByTag('button')
    assert.equal(buttons.length, 2)

    pill.dispatchEvent(new FakeEvent('focusin'))
    // Focus moves from first button to close button inside the same pill -> stays paused
    pill.dispatchEvent(new FakeEvent('focusout', { relatedTarget: buttons[1] }))
    await sleep(120)
    assert.ok(dom.getShadow()?.findByClass('bc-pill'), 'Pill should stay paused during internal focus change')

    // Focus leaves pill completely -> resumes and dismisses
    pill.dispatchEvent(new FakeEvent('focusout', { relatedTarget: null }))
    await sleep(120)
    assert.equal(dom.getShadow(), null, 'Timed pill should dismiss after focus leaves')
  })

  it('defines visible :focus-visible outlines and >= 4.5:1 WCAG AA contrast on primary button', () => {
    assert.match(OVERLAY_CSS, /\.bc-btn:focus-visible[\s\S]*outline:\s*2px solid #ffffff/)
    assert.match(OVERLAY_CSS, /\.bc-close:focus-visible[\s\S]*outline:\s*2px solid #ffffff/)

    const primaryMatch = OVERLAY_CSS.match(/\.bc-btn\[data-primary="1"\]\s*\{([^}]+)\}/)
    assert.ok(primaryMatch, 'Primary button style block should exist')
    const primaryBg = primaryMatch[1].match(/(?:^|[;\s])background:\s*(#[0-9a-fA-F]{6})/)?.[1]
    const primaryFg = primaryMatch[1].match(/(?:^|[;\s])color:\s*(#[0-9a-fA-F]{6})/)?.[1]
    assert.ok(primaryBg && primaryFg, 'Primary button should specify hex background and foreground')

    const ratio = contrastRatio(primaryFg, primaryBg)
    assert.ok(ratio >= 4.5, `Primary button contrast ${ratio.toFixed(2)}:1 must be >= 4.5:1`)

    const hoverMatch = OVERLAY_CSS.match(/\.bc-btn\[data-primary="1"\]:hover\s*\{([^}]+)\}/)
    assert.ok(hoverMatch, 'Primary button hover style block should exist')
    const hoverBg = hoverMatch[1].match(/background:\s*(#[0-9a-fA-F]{6})/)?.[1]
    assert.ok(hoverBg, 'Primary button hover should specify hex background')
    const hoverRatio = contrastRatio(primaryFg, hoverBg)
    assert.ok(hoverRatio >= 4.5, `Primary button hover contrast ${hoverRatio.toFixed(2)}:1 must be >= 4.5:1`)
  })

  it('always renders a close button on actionable toasts and supports persistent and timed hover/focus pause', async () => {
    const overlay = new LazyOverlay()
    let triggered = false
    let dismissed = false

    // 1. Persistent actionable toast (durationMs = 0) stays mounted and exposes close button + shortcut metadata
    overlay.showToast(
      '已将 4,000 字长文本转为附件',
      'success',
      0,
      {
        label: '改贴原文',
        title: '改贴原文 (Alt+Shift+U)',
        ariaKeyShortcuts: 'Alt+Shift+U',
        onClick: () => {
          triggered = true
        }
      },
      () => {
        dismissed = true
      }
    )

    await sleep(80)
    const persistentToast = dom.getShadow()?.findByClass('bc-toast')
    assert.ok(persistentToast, 'Persistent actionable toast must remain visible')
    const actionBtn = persistentToast.findByClass('bc-btn')
    assert.ok(actionBtn, 'Action button should render')
    assert.equal(actionBtn.getAttribute('aria-keyshortcuts'), 'Alt+Shift+U')
    assert.equal(actionBtn.getAttribute('title'), '改贴原文 (Alt+Shift+U)')

    const closeBtn = persistentToast.findByClass('bc-close')
    assert.ok(closeBtn, 'Persistent actionable toast must render close button')
    assert.equal(closeBtn.getAttribute('aria-label'), '关闭')
    assert.equal(closeBtn.children[0]?.getAttribute('aria-hidden'), 'true')

    closeBtn.dispatchEvent(new FakeEvent('click'))
    assert.equal(dom.getShadow(), null, 'Close button should dismiss persistent toast')
    assert.equal(dismissed, true)
    assert.equal(triggered, false)

    // 2. Timed actionable toast still renders close button and pauses on hover/focus
    overlay.showToast('限时操作提示', 'success', 70, {
      label: '改贴原文',
      onClick: () => {
        triggered = true
      }
    })
    const timedToast = dom.getShadow()?.findByClass('bc-toast')
    assert.ok(timedToast)
    assert.ok(timedToast.findByClass('bc-close'), 'Timed actionable toast must also render close button')

    timedToast.dispatchEvent(new FakeEvent('mouseenter'))
    await sleep(110)
    assert.ok(dom.getShadow()?.findByClass('bc-toast'), 'Timed actionable toast must stay paused while hovered')

    timedToast.dispatchEvent(new FakeEvent('focusin'))
    timedToast.dispatchEvent(new FakeEvent('mouseleave'))
    await sleep(110)
    assert.ok(dom.getShadow()?.findByClass('bc-toast'), 'Timed actionable toast must stay paused while focused')

    timedToast.dispatchEvent(new FakeEvent('focusout', { relatedTarget: null }))
    await sleep(120)
    assert.equal(dom.getShadow(), null, 'Timed actionable toast should dismiss after hover and focus leave')
  })

  it('binds bubbling document Escape only for sticky overlays without blocking host Escape', () => {
    const overlay = new LazyOverlay()

    // 1. Timed toast must NOT bind document Escape or be dismissed by host Escape
    overlay.showToast('限时提示', 'info', 5000)
    assert.equal(dom.getDocumentListenerCount('keydown'), 0)
    const timedEsc = new FakeEvent('keydown', { key: 'Escape' })
    dom.dispatchDocumentEvent(timedEsc)
    assert.equal(timedEsc.defaultPrevented, false)
    assert.equal(timedEsc.propagationStopped, false)
    assert.ok(dom.getShadow()?.findByClass('bc-toast'), 'Timed toast must remain visible on host Escape')
    overlay.hideToast()

    // 2. Sticky toast (durationMs = 0) binds bubbling document Escape, ignores defaultPrevented/modifiers,
    //    dismisses without preventing/stopping propagation, and unbinds listener on hide
    let dismissed = false
    overlay.showToast('常驻提示', 'error', 0, undefined, () => {
      dismissed = true
    })
    assert.equal(dom.getDocumentListenerCount('keydown'), 1)

    const preventedEsc = new FakeEvent('keydown', { key: 'Escape', defaultPrevented: true })
    dom.dispatchDocumentEvent(preventedEsc)
    assert.ok(dom.getShadow()?.findByClass('bc-toast'), 'Already-handled Escape must not dismiss sticky toast')

    const modifiedEsc = new FakeEvent('keydown', { key: 'Escape', ctrlKey: true })
    dom.dispatchDocumentEvent(modifiedEsc)
    assert.ok(dom.getShadow()?.findByClass('bc-toast'), 'Modified Escape must not dismiss sticky toast')

    const plainEsc = new FakeEvent('keydown', { key: 'Escape' })
    dom.dispatchDocumentEvent(plainEsc)
    assert.equal(plainEsc.defaultPrevented, false, 'Bubbling document Escape must not preventDefault host Escape')
    assert.equal(plainEsc.propagationStopped, false, 'Bubbling document Escape must not stopPropagation')
    assert.equal(dom.getShadow(), null, 'Unhandled bubbling Escape should dismiss sticky toast')
    assert.equal(dismissed, true)
    assert.equal(dom.getDocumentListenerCount('keydown'), 0, 'Document keydown listener must unbind after dismiss')
  })

  it('dismisses sticky toast via document-level Escape without stealing focus or hijacking page input', () => {
    const overlay = new LazyOverlay()
    let dismissed = 0

    overlay.showToast(
      '粘性密钥拦截提示',
      'error',
      0,
      [{ label: '脱敏并附加', primary: true, onClick: () => {} }],
      () => {
        dismissed += 1
      }
    )

    assert.equal(dom.getDocumentListenerCount('keydown'), 1)

    // Non-Escape key, IME composing Escape, modified Escape, and already-handled Escape must be ignored
    const normalKey = new FakeEvent('keydown', { key: 'a' })
    dom.dispatchDocumentEvent(normalKey)
    assert.equal(normalKey.defaultPrevented, false)
    assert.ok(dom.getShadow()?.findByClass('bc-toast'))

    dom.dispatchDocumentEvent(new FakeEvent('keydown', { key: 'Escape', isComposing: true }))
    assert.ok(dom.getShadow()?.findByClass('bc-toast'))

    dom.dispatchDocumentEvent(new FakeEvent('keydown', { key: 'Escape', ctrlKey: true }))
    assert.ok(dom.getShadow()?.findByClass('bc-toast'))

    dom.dispatchDocumentEvent(new FakeEvent('keydown', { key: 'Escape', defaultPrevented: true }))
    assert.ok(dom.getShadow()?.findByClass('bc-toast'))
    assert.equal(dismissed, 0)

    // Plain unmodified Escape at document level dismisses sticky toast and cleans up listener
    const plainEsc = new FakeEvent('keydown', { key: 'Escape' })
    dom.dispatchDocumentEvent(plainEsc)
    assert.equal(plainEsc.defaultPrevented, false, 'document-level Escape should not hijack page default handling')
    assert.equal(dismissed, 1)
    assert.equal(dom.getShadow(), null)
    assert.equal(dom.getDocumentListenerCount('keydown'), 0)
  })

  it('keeps toast open when action canClick guard returns false', () => {
    const overlay = new LazyOverlay()
    let allowed = false
    let clicked = 0
    let dismissed = 0

    overlay.showToast(
      '粘性提示',
      'error',
      0,
      [
        {
          label: '脱敏并附加',
          primary: true,
          canClick: () => allowed,
          onClick: () => {
            clicked += 1
          }
        }
      ],
      () => {
        dismissed += 1
      }
    )

    const toast = dom.getShadow()?.findByClass('bc-toast')
    assert.ok(toast)
    const primaryBtn = toast.findAllByTag('button')[0]

    // Blocked while canClick() === false: toast remains mounted and onClick/onDismiss are not invoked
    primaryBtn.dispatchEvent(new FakeEvent('click'))
    assert.equal(clicked, 0)
    assert.equal(dismissed, 0)
    assert.ok(dom.getShadow()?.findByClass('bc-toast'))

    // Allowed once canClick() === true
    allowed = true
    primaryBtn.dispatchEvent(new FakeEvent('click'))
    assert.equal(clicked, 1)
    assert.equal(dismissed, 0)
    assert.equal(dom.getShadow(), null)
    assert.equal(dom.getDocumentListenerCount('keydown'), 0)
  })
})
