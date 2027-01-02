import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import {
  WORKBENCH_CLEAR_UNDO_MS,
  type WorkbenchArchiveSource,
  WorkbenchClearUndoState
} from '../browser-extension/src/shared/workbenchUndo'
import {
  type FocusableElementLike,
  focusFirstVisible,
  restoreFocusIfContained
} from '../browser-extension/src/sidepanel/focusHandoff'
import { readSidepanelProductionSources } from './helpers/sidepanelSources'

interface FakeItem {
  id: string
  relativePath: string
}

function createFakeScheduler(initialNow = 1_000) {
  let nextId = 1
  let currentNow = initialNow
  const timers = new Map<number, { fn: () => void; ms: number; cleared: boolean }>()

  return {
    timers,
    advanceNow(deltaMs: number) {
      currentNow += deltaMs
    },
    scheduler: {
      setTimeout(fn: () => void, ms: number) {
        const id = nextId++
        timers.set(id, { fn, ms, cleared: false })
        return id as unknown as ReturnType<typeof setTimeout>
      },
      clearTimeout(handle: ReturnType<typeof setTimeout>) {
        const entry = timers.get(handle as unknown as number)
        if (entry) entry.cleared = true
      },
      now() {
        return currentNow
      }
    },
    fireAllActive() {
      for (const entry of timers.values()) {
        if (!entry.cleared) {
          entry.cleared = true
          entry.fn()
        }
      }
    }
  }
}

describe('WorkbenchClearUndoState', () => {
  it('captures an isolated snapshot with bounded default auto-expire window (15s) and restores via take()', () => {
    const fake = createFakeScheduler()
    const undoState = new WorkbenchClearUndoState<FakeItem>(fake.scheduler)

    const items: FakeItem[] = [
      { id: '1', relativePath: 'src/index.ts' },
      { id: '2', relativePath: '.env.local' }
    ]
    const uncheckedIds = new Set<string>(['2'])
    const archiveSource: WorkbenchArchiveSource = {
      bytes: new Uint8Array([1, 2, 3]),
      name: 'bundle.zip',
      initialCount: 2
    }

    let expired = false
    const captured = undoState.capture(items, uncheckedIds, archiveSource, () => {
      expired = true
    })

    assert.equal(WORKBENCH_CLEAR_UNDO_MS, 15_000)
    assert.equal(captured.clearedCount, 2)
    assert.equal(fake.timers.size, 1)
    assert.equal(fake.timers.get(1)?.ms, WORKBENCH_CLEAR_UNDO_MS)

    // Mutate caller state after capture (simulating clear)
    items.length = 0
    uncheckedIds.clear()

    const restored = undoState.take()
    assert.ok(restored)
    assert.equal(restored.items.length, 2)
    assert.equal(restored.items[0].relativePath, 'src/index.ts')
    assert.equal(restored.items[1].relativePath, '.env.local')
    assert.deepEqual(Array.from(restored.uncheckedIds), ['2'])
    assert.equal(restored.lastArchiveSource, archiveSource)
    assert.equal(undoState.get(), null)
    assert.equal(fake.timers.get(1)?.cleared, true)

    // Second take returns null and expiration callback never fires
    assert.equal(undoState.take(), null)
    fake.fireAllActive()
    assert.equal(expired, false)
  })

  it('releases the snapshot and invokes onExpire when the bounded timer fires', () => {
    const fake = createFakeScheduler()
    const undoState = new WorkbenchClearUndoState<FakeItem>(fake.scheduler)

    let expireCount = 0
    undoState.capture([{ id: '1', relativePath: 'a.ts' }], new Set(), null, () => {
      expireCount++
    })

    assert.equal(fake.timers.size, 1)
    assert.equal(fake.timers.get(1)?.ms, WORKBENCH_CLEAR_UNDO_MS)
    assert.ok(undoState.get())
    fake.fireAllActive()

    assert.equal(expireCount, 1)
    assert.equal(undoState.get(), null)
    assert.equal(undoState.take(), null)
  })

  it('pauses countdown while hovered/focused and resumes with remaining duration on leave', () => {
    const fake = createFakeScheduler(10_000)
    const undoState = new WorkbenchClearUndoState<FakeItem>(fake.scheduler)

    let expireCount = 0
    undoState.capture([{ id: '1', relativePath: 'a.ts' }], new Set(), null, () => {
      expireCount++
    })

    assert.equal(fake.timers.size, 1)
    assert.equal(fake.timers.get(1)?.ms, 15_000)
    assert.equal(undoState.isPaused(), false)

    // 4 seconds elapse before pointer/focus enters the undo bar
    fake.advanceNow(4_000)
    assert.equal(undoState.pause(), true)
    assert.equal(undoState.pause(), false)
    assert.equal(undoState.isPaused(), true)
    assert.equal(undoState.getRemainingMs(), 11_000)
    assert.equal(fake.timers.get(1)?.cleared, true)

    // While paused, no active timer can expire the snapshot
    fake.advanceNow(30_000)
    fake.fireAllActive()
    assert.equal(expireCount, 0)
    assert.ok(undoState.get())

    // Pointer/focus leaves -> resumes with remaining 11_000ms
    assert.equal(undoState.resume(), true)
    assert.equal(undoState.resume(), false)
    assert.equal(undoState.isPaused(), false)
    assert.equal(fake.timers.size, 2)
    assert.equal(fake.timers.get(2)?.ms, 11_000)
    assert.equal(fake.timers.get(2)?.cleared, false)

    // When resumed timer fires, snapshot is released to protect low-memory budget
    fake.fireAllActive()
    assert.equal(expireCount, 1)
    assert.equal(undoState.get(), null)
  })

  it('clears the timer and releases snapshot on discard() (dismiss or new files loaded)', () => {
    const fake = createFakeScheduler()
    const undoState = new WorkbenchClearUndoState<FakeItem>(fake.scheduler)

    let expired = false
    undoState.capture([{ id: '1', relativePath: 'a.ts' }], new Set(), null, () => {
      expired = true
    })

    assert.equal(undoState.discard(), true)
    assert.equal(undoState.discard(), false)
    assert.equal(undoState.get(), null)
    assert.equal(fake.timers.get(1)?.cleared, true)

    fake.fireAllActive()
    assert.equal(expired, false)
  })

  it('cancels prior timer when capture() is called again', () => {
    const fake = createFakeScheduler()
    const undoState = new WorkbenchClearUndoState<FakeItem>(fake.scheduler)

    let firstExpired = false
    let secondExpired = false
    undoState.capture([{ id: '1', relativePath: 'a.ts' }], new Set(), null, () => {
      firstExpired = true
    })
    undoState.capture(
      [
        { id: '2', relativePath: 'b.ts' },
        { id: '3', relativePath: 'c.ts' }
      ],
      new Set(['3']),
      null,
      () => {
        secondExpired = true
      }
    )

    assert.equal(fake.timers.get(1)?.cleared, true)
    assert.equal(fake.timers.get(2)?.cleared, false)
    assert.equal(undoState.get()?.clearedCount, 2)

    fake.fireAllActive()
    assert.equal(firstExpired, false)
    assert.equal(secondExpired, true)
    assert.equal(undoState.get(), null)
  })
})

function createMockFocusable(
  id: string,
  options: {
    isConnected?: boolean
    hidden?: boolean
    disabled?: boolean
    ariaDisabled?: string | null
    hasHiddenClass?: boolean
    hasHiddenAncestor?: boolean
    parentElement?: FocusableElementLike | null
  } = {}
): FocusableElementLike & { id: string; focused: number } {
  const el: FocusableElementLike & { id: string; focused: number } = {
    id,
    focused: 0,
    isConnected: options.isConnected ?? true,
    hidden: options.hidden ?? false,
    disabled: options.disabled ?? false,
    parentElement: options.parentElement ?? null,
    classList: {
      contains: (token: string) => token === 'hidden' && Boolean(options.hasHiddenClass)
    },
    getAttribute: (name: string) => (name === 'aria-disabled' ? (options.ariaDisabled ?? null) : null),
    closest: (selector: string) =>
      selector.includes('.hidden') && options.hasHiddenAncestor ? { hidden: true } : null,
    focus() {
      el.focused++
    }
  }
  return el
}

describe('Sidepanel focus handoff helpers', () => {
  it('focuses the first connected, visible, and enabled candidate (excluding aria-disabled="true")', () => {
    const disconnected = createMockFocusable('disconnected', { isConnected: false })
    const hiddenAttr = createMockFocusable('hidden-attr', { hidden: true })
    const hiddenClass = createMockFocusable('hidden-class', { hasHiddenClass: true })
    const hiddenAncestor = createMockFocusable('hidden-ancestor', { hasHiddenAncestor: true })
    const disabledBtn = createMockFocusable('disabled-btn', { disabled: true })
    const ariaDisabledBtn = createMockFocusable('aria-disabled-btn', { ariaDisabled: 'true' })
    const validBtn = createMockFocusable('valid-btn', { ariaDisabled: 'false' })
    const fallbackBtn = createMockFocusable('fallback-btn')

    const focused = focusFirstVisible([
      null,
      undefined,
      disconnected,
      hiddenAttr,
      hiddenClass,
      hiddenAncestor,
      disabledBtn,
      ariaDisabledBtn,
      validBtn,
      fallbackBtn
    ])

    assert.equal(focused, validBtn)
    assert.equal(validBtn.focused, 1)
    assert.equal(fallbackBtn.focused, 0)
    assert.equal(disabledBtn.focused, 0)
    assert.equal(ariaDisabledBtn.focused, 0)
  })

  it('skips candidates under ancestors hidden via computed display:none or visibility:hidden (e.g. inactive .tab-panel)', () => {
    const inactiveTabPanel = createMockFocusable('panel-pack')
    const groupHeader = createMockFocusable('group-header', { parentElement: inactiveTabPanel })
    const clearBtnInInactiveTab = createMockFocusable('btn-clear-workbench', { parentElement: groupHeader })
    const visibilityHiddenWrapper = createMockFocusable('hidden-wrapper')
    const btnInVisibilityHidden = createMockFocusable('btn-vis-hidden', { parentElement: visibilityHiddenWrapper })
    const activeTabBtn = createMockFocusable('tab-library')

    const styleMap = new Map<unknown, { display: string; visibility: string }>([
      [inactiveTabPanel, { display: 'none', visibility: 'visible' }],
      [groupHeader, { display: 'flex', visibility: 'visible' }],
      [clearBtnInInactiveTab, { display: 'inline-block', visibility: 'visible' }],
      [visibilityHiddenWrapper, { display: 'block', visibility: 'hidden' }],
      [btnInVisibilityHidden, { display: 'inline-block', visibility: 'visible' }],
      [activeTabBtn, { display: 'inline-flex', visibility: 'visible' }]
    ])

    const originalGetComputedStyle = globalThis.getComputedStyle
    globalThis.getComputedStyle = ((el: unknown) =>
      (styleMap.get(el) ?? {
        display: 'block',
        visibility: 'visible'
      }) as CSSStyleDeclaration) as typeof getComputedStyle

    try {
      const focused = focusFirstVisible([clearBtnInInactiveTab, btnInVisibilityHidden, activeTabBtn])
      assert.equal(focused, activeTabBtn)
      assert.equal(clearBtnInInactiveTab.focused, 0)
      assert.equal(btnInVisibilityHidden.focused, 0)
      assert.equal(activeTabBtn.focused, 1)
    } finally {
      globalThis.getComputedStyle = originalGetComputedStyle
    }
  })

  it('restoreFocusIfContained moves focus only when activeElement is inside the hiding container', () => {
    const undoBtn = createMockFocusable('btn-undo-clear')
    const outsideInput = createMockFocusable('bc-paste-input')
    const clearBtn = createMockFocusable('btn-clear-workbench', { disabled: true })
    const selectAllBtn = createMockFocusable('btn-select-all')
    const undoBar = {
      contains: (node: unknown) => node === undoBtn
    }

    // Background import hides undo bar while focus is outside -> must not steal focus
    const ignored = restoreFocusIfContained(undoBar, [clearBtn, selectAllBtn], outsideInput)
    assert.equal(ignored, null)
    assert.equal(selectAllBtn.focused, 0)

    // Dismissing undo bar while focus is inside -> moves focus to first enabled candidate
    const moved = restoreFocusIfContained(undoBar, [clearBtn, selectAllBtn], undoBtn)
    assert.equal(moved, selectAllBtn)
    assert.equal(clearBtn.focused, 0)
    assert.equal(selectAllBtn.focused, 1)
  })
})

describe('Sidepanel workbench clear & undo bar structure', () => {
  const htmlPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/index.html')
  const workbenchViewPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/workbenchView.ts')
  const localLibraryViewPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/localLibraryView.ts')
  const stylesCssPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/styles.css')
  const html = fs.readFileSync(htmlPath, 'utf8')
  const workbenchViewTs = fs.readFileSync(workbenchViewPath, 'utf8')
  const localLibraryViewTs = fs.readFileSync(localLibraryViewPath, 'utf8')
  const stylesCss = fs.readFileSync(stylesCssPath, 'utf8')

  it('renders only #btn-theme-toggle in .header-actions and removes #btn-clear-all', () => {
    assert.doesNotMatch(html, /id="btn-clear-all"/)
    const headerActionsMatch = html.match(/<div class="header-actions">([\s\S]*?)<\/div>/)
    assert.ok(headerActionsMatch, '.header-actions block should exist')
    const buttonIds = Array.from(headerActionsMatch[1].matchAll(/id="([^"]+)"/g), (m) => m[1])
    assert.deepEqual(buttonIds, ['btn-theme-toggle'])
  })

  it('places disabled destructive #btn-clear-workbench inside the workbench file list .group-header', () => {
    assert.match(
      html,
      /id="pack-count-label"[\s\S]*?id="btn-select-all"[\s\S]*?id="btn-select-none"[\s\S]*?<button[^>]*id="btn-clear-workbench"[^>]*class="link danger-text"[^>]*disabled[^>]*>清空列表<\/button>/
    )
  })

  it('renders #status-undo-bar with role="status", aria-live="polite", Undo, and dismiss above #status-bar', () => {
    assert.match(
      html,
      /<section[\s\S]*?id="status-undo-bar"[\s\S]*?role="status"[\s\S]*?aria-live="polite"[\s\S]*?id="status-undo-label"[\s\S]*?id="btn-undo-clear"[^>]*>撤销<\/button>[\s\S]*?id="btn-undo-dismiss"[\s\S]*?<\/section>\s*<footer id="status-bar"/
    )
  })

  it('scopes clearWorkbenchList in workbenchView.ts without clearing pending background archives, paste input, or recovery bar', () => {
    const fnMatch = workbenchViewTs.match(/function clearWorkbenchList\([^)]*\): void \{([\s\S]*?)\n\}/)
    assert.ok(fnMatch, 'clearWorkbenchList() should exist in sidepanel/workbenchView.ts')
    const body = fnMatch[1]
    assert.doesNotMatch(body, /clearPendingArchiveInBackground/)
    assert.doesNotMatch(body, /clearRecoveryActions/)
    assert.doesNotMatch(body, /bc-paste-input/)
    assert.doesNotMatch(body, /plain-text-controls/)
    assert.match(body, /clearUndoState\.capture\(/)
    assert.match(body, /shouldMoveFocusToUndo/)
    const sidepanelSources = readSidepanelProductionSources()
    assert.ok(sidepanelSources.length > 0, 'expected sidepanel production TypeScript sources')
    for (const { fileName, source } of sidepanelSources) {
      assert.doesNotMatch(source, /5 秒内可撤销/, `${fileName} must not contain stale 5 秒内可撤销 copy`)
    }
    assert.match(workbenchViewTs, /undoBar\.addEventListener\('mouseenter'/)
    assert.match(workbenchViewTs, /undoBar\.addEventListener\('focusin'/)
    assert.match(workbenchViewTs, /\.tabs \.tab\.active/)
  })

  it('uses aria-disabled instead of disabled on #btn-lib-refresh and keeps matching disabled CSS', () => {
    assert.doesNotMatch(localLibraryViewTs, /refreshBtn\.disabled\s*=\s*snapshot\.loading/)
    assert.match(
      localLibraryViewTs,
      /refreshBtn\.setAttribute\(\s*['"]aria-disabled['"]\s*,\s*snapshot\.loading\s*\?\s*['"]true['"]\s*:\s*['"]false['"]\s*\)/
    )
    assert.match(localLibraryViewTs, /libRefreshBtn\.getAttribute\(\s*['"]aria-disabled['"]\s*\)\s*===\s*['"]true['"]/)
    assert.match(stylesCss, /\.link\[aria-disabled="true"\]/)
    assert.match(stylesCss, /\.link:hover:not\(:disabled\):not\(\[aria-disabled="true"\]\)/)
  })
})
