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

interface FakeItem {
  id: string
  relativePath: string
}

function createFakeScheduler() {
  let nextId = 1
  const timers = new Map<number, { fn: () => void; ms: number; cleared: boolean }>()

  return {
    timers,
    scheduler: {
      setTimeout(fn: () => void, ms: number) {
        const id = nextId++
        timers.set(id, { fn, ms, cleared: false })
        return id as unknown as ReturnType<typeof setTimeout>
      },
      clearTimeout(handle: ReturnType<typeof setTimeout>) {
        const entry = timers.get(handle as unknown as number)
        if (entry) entry.cleared = true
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
  it('captures an isolated persistent snapshot by default (WORKBENCH_CLEAR_UNDO_MS === 0) without scheduling a timer', () => {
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

    assert.equal(WORKBENCH_CLEAR_UNDO_MS, 0)
    assert.equal(captured.clearedCount, 2)
    assert.equal(fake.timers.size, 0)

    // Mutate caller state after capture (simulating clear)
    items.length = 0
    uncheckedIds.clear()

    // Firing timers does not expire a persistent snapshot
    fake.fireAllActive()
    assert.equal(expired, false)
    assert.ok(undoState.get())

    const restored = undoState.take()
    assert.ok(restored)
    assert.equal(restored.items.length, 2)
    assert.equal(restored.items[0].relativePath, 'src/index.ts')
    assert.equal(restored.items[1].relativePath, '.env.local')
    assert.deepEqual(Array.from(restored.uncheckedIds), ['2'])
    assert.equal(restored.lastArchiveSource, archiveSource)
    assert.equal(undoState.get(), null)

    // Second take returns null
    assert.equal(undoState.take(), null)
  })

  it('releases the snapshot and invokes onExpire when an explicit durationMs > 0 timer fires', () => {
    const fake = createFakeScheduler()
    const undoState = new WorkbenchClearUndoState<FakeItem>(fake.scheduler)

    let expireCount = 0
    undoState.capture(
      [{ id: '1', relativePath: 'a.ts' }],
      new Set(),
      null,
      () => {
        expireCount++
      },
      5_000
    )

    assert.equal(fake.timers.size, 1)
    assert.equal(fake.timers.get(1)?.ms, 5_000)
    assert.ok(undoState.get())
    fake.fireAllActive()

    assert.equal(expireCount, 1)
    assert.equal(undoState.get(), null)
    assert.equal(undoState.take(), null)
  })

  it('clears an explicit timer and releases snapshot on discard() (dismiss or new files loaded)', () => {
    const fake = createFakeScheduler()
    const undoState = new WorkbenchClearUndoState<FakeItem>(fake.scheduler)

    let expired = false
    undoState.capture(
      [{ id: '1', relativePath: 'a.ts' }],
      new Set(),
      null,
      () => {
        expired = true
      },
      5_000
    )

    assert.equal(undoState.discard(), true)
    assert.equal(undoState.discard(), false)
    assert.equal(undoState.get(), null)
    assert.equal(fake.timers.get(1)?.cleared, true)

    fake.fireAllActive()
    assert.equal(expired, false)
  })

  it('cancels prior explicit timer when capture() is called again', () => {
    const fake = createFakeScheduler()
    const undoState = new WorkbenchClearUndoState<FakeItem>(fake.scheduler)

    let firstExpired = false
    let secondExpired = false
    undoState.capture(
      [{ id: '1', relativePath: 'a.ts' }],
      new Set(),
      null,
      () => {
        firstExpired = true
      },
      5_000
    )
    undoState.capture(
      [
        { id: '2', relativePath: 'b.ts' },
        { id: '3', relativePath: 'c.ts' }
      ],
      new Set(['3']),
      null,
      () => {
        secondExpired = true
      },
      5_000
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
    hasHiddenClass?: boolean
    hasHiddenAncestor?: boolean
  } = {}
): FocusableElementLike & { id: string; focused: number } {
  const el = {
    id,
    focused: 0,
    isConnected: options.isConnected ?? true,
    hidden: options.hidden ?? false,
    disabled: options.disabled ?? false,
    classList: {
      contains: (token: string) => token === 'hidden' && Boolean(options.hasHiddenClass)
    },
    closest: (selector: string) =>
      selector.includes('.hidden') && options.hasHiddenAncestor ? { hidden: true } : null,
    focus() {
      el.focused++
    }
  }
  return el
}

describe('Sidepanel focus handoff helpers', () => {
  it('focuses the first connected, visible, and enabled candidate', () => {
    const disconnected = createMockFocusable('disconnected', { isConnected: false })
    const hiddenAttr = createMockFocusable('hidden-attr', { hidden: true })
    const hiddenClass = createMockFocusable('hidden-class', { hasHiddenClass: true })
    const hiddenAncestor = createMockFocusable('hidden-ancestor', { hasHiddenAncestor: true })
    const disabledBtn = createMockFocusable('disabled-btn', { disabled: true })
    const validBtn = createMockFocusable('valid-btn')
    const fallbackBtn = createMockFocusable('fallback-btn')

    const focused = focusFirstVisible([
      null,
      undefined,
      disconnected,
      hiddenAttr,
      hiddenClass,
      hiddenAncestor,
      disabledBtn,
      validBtn,
      fallbackBtn
    ])

    assert.equal(focused, validBtn)
    assert.equal(validBtn.focused, 1)
    assert.equal(fallbackBtn.focused, 0)
    assert.equal(disabledBtn.focused, 0)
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
  const mainTsPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/main.ts')
  const html = fs.readFileSync(htmlPath, 'utf8')
  const mainTs = fs.readFileSync(mainTsPath, 'utf8')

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

  it('scopes clearWorkbenchList in main.ts without clearing pending background archives, paste input, or recovery bar', () => {
    const fnMatch = mainTs.match(/function clearWorkbenchList\(\): void \{([\s\S]*?)\n\}/)
    assert.ok(fnMatch, 'clearWorkbenchList() should exist in sidepanel/main.ts')
    const body = fnMatch[1]
    assert.doesNotMatch(body, /clearPendingArchiveInBackground/)
    assert.doesNotMatch(body, /clearRecoveryActions/)
    assert.doesNotMatch(body, /bc-paste-input/)
    assert.doesNotMatch(body, /plain-text-controls/)
    assert.match(body, /clearUndoState\.capture\(/)
    assert.doesNotMatch(mainTs, /5 秒内可撤销/)
  })

  it('uses aria-disabled instead of disabled on #btn-lib-refresh to preserve keyboard focus during loading', () => {
    assert.doesNotMatch(mainTs, /refreshBtn\.disabled\s*=\s*snapshot\.loading/)
    assert.match(
      mainTs,
      /refreshBtn\.setAttribute\(\s*['"]aria-disabled['"]\s*,\s*snapshot\.loading\s*\?\s*['"]true['"]\s*:\s*['"]false['"]\s*\)/
    )
    assert.match(mainTs, /libRefreshBtn\.getAttribute\(\s*['"]aria-disabled['"]\s*\)\s*===\s*['"]true['"]/)
  })
})
