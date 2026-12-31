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

export const WORKBENCH_CLEAR_UNDO_MS = 5_000

export interface UndoTimerScheduler {
  setTimeout: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>
  clearTimeout: (handle: ReturnType<typeof setTimeout>) => void
}

const DEFAULT_SCHEDULER: UndoTimerScheduler = {
  setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms),
  clearTimeout: (handle) => globalThis.clearTimeout(handle)
}

export class WorkbenchClearUndoState<T> {
  private snapshot: WorkbenchClearSnapshot<T> | null = null
  private timer: ReturnType<typeof setTimeout> | null = null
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
    if (durationMs > 0) {
      this.timer = this.scheduler.setTimeout(() => {
        this.timer = null
        this.snapshot = null
        onExpire()
      }, durationMs)
    }
    return snapshot
  }

  public get(): WorkbenchClearSnapshot<T> | null {
    return this.snapshot
  }

  public take(): WorkbenchClearSnapshot<T> | null {
    this.clearTimer()
    const current = this.snapshot
    this.snapshot = null
    return current
  }

  public discard(): boolean {
    this.clearTimer()
    const hadSnapshot = this.snapshot !== null
    this.snapshot = null
    return hadSnapshot
  }

  private clearTimer(): void {
    if (this.timer !== null) {
      this.scheduler.clearTimeout(this.timer)
      this.timer = null
    }
  }
}
