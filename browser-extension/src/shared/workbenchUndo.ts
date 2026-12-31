export interface WorkbenchArchiveSource {
  bytes: Uint8Array
  name: string
  initialCount: number
}

export interface WorkbenchClearSnapshot<T> {
  items: T[]
  uncheckedIds: Set<string>
  lastArchiveSource: WorkbenchArchiveSource | null
  clearedCount: number
}

export const WORKBENCH_CLEAR_UNDO_MS = 15_000

export interface UndoTimerScheduler {
  setTimeout: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>
  clearTimeout: (handle: ReturnType<typeof setTimeout>) => void
  now?: () => number
}

const DEFAULT_SCHEDULER: UndoTimerScheduler = {
  setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms),
  clearTimeout: (handle) => globalThis.clearTimeout(handle),
  now: () => Date.now()
}

export class WorkbenchClearUndoState<T> {
  private snapshot: WorkbenchClearSnapshot<T> | null = null
  private timer: ReturnType<typeof setTimeout> | null = null
  private onExpire: (() => void) | null = null
  private remainingMs = 0
  private startedAtMs: number | null = null
  private paused = false
  private readonly scheduler: UndoTimerScheduler

  constructor(scheduler: UndoTimerScheduler = DEFAULT_SCHEDULER) {
    this.scheduler = scheduler
  }

  public capture(
    items: readonly T[],
    uncheckedIds: ReadonlySet<string>,
    lastArchiveSource: WorkbenchArchiveSource | null,
    onExpire: () => void,
    durationMs = WORKBENCH_CLEAR_UNDO_MS
  ): WorkbenchClearSnapshot<T> {
    this.clearTimer()
    const snapshot: WorkbenchClearSnapshot<T> = {
      items: [...items],
      uncheckedIds: new Set(uncheckedIds),
      lastArchiveSource,
      clearedCount: items.length
    }
    this.snapshot = snapshot
    this.onExpire = onExpire
    this.paused = false
    if (durationMs > 0) {
      this.remainingMs = durationMs
      this.scheduleTimer(durationMs)
    } else {
      this.remainingMs = 0
      this.startedAtMs = null
    }
    return snapshot
  }

  public pause(): boolean {
    if (!this.snapshot || this.paused || this.timer === null) return false
    const elapsed = this.startedAtMs !== null ? Math.max(0, this.getNow() - this.startedAtMs) : 0
    this.remainingMs = Math.max(1, this.remainingMs - elapsed)
    this.clearTimer()
    this.paused = true
    return true
  }

  public resume(): boolean {
    if (!this.snapshot || !this.paused) return false
    this.paused = false
    if (this.remainingMs > 0) {
      this.scheduleTimer(this.remainingMs)
      return true
    }
    return false
  }

  public isPaused(): boolean {
    return this.paused
  }

  public getRemainingMs(): number {
    return this.remainingMs
  }

  public get(): WorkbenchClearSnapshot<T> | null {
    return this.snapshot
  }

  public take(): WorkbenchClearSnapshot<T> | null {
    this.clearTimer()
    const current = this.snapshot
    this.snapshot = null
    this.onExpire = null
    this.remainingMs = 0
    this.paused = false
    return current
  }

  public discard(): boolean {
    this.clearTimer()
    const hadSnapshot = this.snapshot !== null
    this.snapshot = null
    this.onExpire = null
    this.remainingMs = 0
    this.paused = false
    return hadSnapshot
  }

  private getNow(): number {
    return typeof this.scheduler.now === 'function' ? this.scheduler.now() : Date.now()
  }

  private scheduleTimer(ms: number): void {
    this.clearTimer()
    this.startedAtMs = this.getNow()
    this.timer = this.scheduler.setTimeout(() => {
      const expire = this.onExpire
      this.timer = null
      this.startedAtMs = null
      this.remainingMs = 0
      this.paused = false
      this.snapshot = null
      this.onExpire = null
      expire?.()
    }, ms)
  }

  private clearTimer(): void {
    if (this.timer !== null) {
      this.scheduler.clearTimeout(this.timer)
      this.timer = null
    }
    this.startedAtMs = null
  }
}
