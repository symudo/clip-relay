import { isSensitivePath, normalizePath } from '../../../protocol/ts/blockclipParser'
import { makeTextFileName } from '../../../protocol/ts/fileNaming'
import { redactSecretsInText, scanTextForSecrets } from '../../../protocol/ts/secretScanner'
import { estimateTokens } from '../../../protocol/ts/tokenEstimator'
import { inferLanguageFromPath, inferMimeFromPath } from '../../../protocol/ts/zipReader'
import type { RestoreMode } from '../shared/settings'
import type { WorkbenchArchiveSource } from '../shared/workbenchUndo'

export interface WorkbenchItemRedactionBackup {
  textContent: string
  bytes: Uint8Array
  estimatedTokens: number
  secretMatchCount: number
  secretRules: string[]
  isSensitive: boolean
  wasUnchecked: boolean
}

export interface WorkbenchItem {
  id: string
  relativePath: string
  bytes: Uint8Array
  isBinary: boolean
  isMedia: boolean
  isSensitive: boolean
  mimeType: string
  language: string
  textContent?: string
  snippetCount: number
  estimatedTokens: number
  secretMatchCount?: number
  secretRules?: string[]
  originalBeforeRedaction?: WorkbenchItemRedactionBackup
}

export const DEMO_ITEMS: WorkbenchItem[] = [
  {
    id: 'demo-1',
    relativePath: 'src/app/index.ts',
    bytes: new TextEncoder().encode('export function boot() {\n  console.log("ClipRelay ready")\n}\n'),
    isBinary: false,
    isMedia: false,
    isSensitive: false,
    mimeType: 'text/typescript',
    language: 'typescript',
    textContent: 'export function boot() {\n  console.log("ClipRelay ready")\n}\n',
    snippetCount: 1,
    estimatedTokens: estimateTokens('export function boot() {\n  console.log("ClipRelay ready")\n}\n')
  },
  {
    id: 'demo-2',
    relativePath: 'assets/ui-bug.png',
    bytes: new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13]),
    isBinary: true,
    isMedia: true,
    isSensitive: false,
    mimeType: 'image/png',
    language: 'png',
    snippetCount: 1,
    estimatedTokens: 0
  },
  {
    id: 'demo-3',
    relativePath: 'docs/architecture.pdf',
    bytes: new TextEncoder().encode('%PDF-1.7\n%%EOF\n'),
    isBinary: true,
    isMedia: true,
    isSensitive: false,
    mimeType: 'application/pdf',
    language: 'pdf',
    snippetCount: 1,
    estimatedTokens: 0
  },
  {
    id: 'demo-4',
    relativePath: '.env.local',
    bytes: new TextEncoder().encode('SECRET_KEY=demo\n'),
    isBinary: false,
    isMedia: false,
    isSensitive: true,
    mimeType: 'text/plain',
    language: 'dotenv',
    textContent: 'SECRET_KEY=demo\n',
    snippetCount: 1,
    estimatedTokens: estimateTokens('SECRET_KEY=demo\n')
  }
]

export interface MergeIntoWorkbenchResult {
  added: number
  touched: number
}

export interface RedactWorkbenchSecretsResult {
  totalRedacted: number
  redactedFiles: number
}

export interface UndoRedactWorkbenchSecretsResult {
  restoredFiles: number
}

export class WorkbenchStore {
  private items: WorkbenchItem[] = []
  private readonly uncheckedIds = new Set<string>()
  private itemSeq = 0
  private lastArchiveSource: WorkbenchArchiveSource | null = null

  getItems(): readonly WorkbenchItem[] {
    return this.items
  }

  getUncheckedIds(): ReadonlySet<string> {
    return this.uncheckedIds
  }

  isChecked(id: string): boolean {
    return !this.uncheckedIds.has(id)
  }

  setChecked(id: string, checked: boolean): void {
    if (checked) this.uncheckedIds.delete(id)
    else this.uncheckedIds.add(id)
  }

  getChosenItems(): WorkbenchItem[] {
    return this.items.filter((i) => !this.uncheckedIds.has(i.id))
  }

  getLastArchiveSource(): WorkbenchArchiveSource | null {
    return this.lastArchiveSource
  }

  setLastArchiveSource(source: WorkbenchArchiveSource | null): void {
    this.lastArchiveSource = source
  }

  nextId(prefix: string): string {
    return `${prefix}_${++this.itemSeq}`
  }

  mergeIntoWorkbench(
    incoming: WorkbenchItem[],
    options: { excludeSensitiveByDefault: boolean }
  ): MergeIntoWorkbenchResult {
    const byPath = new Map<string, number>()
    this.items.forEach((it, idx) => byPath.set(it.relativePath, idx))
    let added = 0
    let touched = 0

    for (const next of incoming) {
      const clean = normalizePath(next.relativePath)
      if (!clean) continue
      touched++
      let secretMatchCount = next.secretMatchCount
      let secretRules = next.secretRules
      if (secretMatchCount === undefined && !next.isBinary && next.textContent !== undefined) {
        const scan = scanTextForSecrets(next.textContent)
        secretMatchCount = scan.matchCount
        secretRules = scan.rules
      }
      const normalized: WorkbenchItem = {
        ...next,
        relativePath: clean,
        secretMatchCount: secretMatchCount ?? 0,
        secretRules: secretRules ?? [],
        isSensitive: isSensitivePath(clean) || (secretMatchCount ?? 0) > 0
      }
      const existingIdx = byPath.get(clean)
      if (existingIdx !== undefined) {
        this.uncheckedIds.delete(this.items[existingIdx].id)
        this.items[existingIdx] = normalized
      } else {
        byPath.set(clean, this.items.length)
        this.items.push(normalized)
        added++
      }
      if (normalized.isSensitive && options.excludeSensitiveByDefault) {
        this.uncheckedIds.add(normalized.id)
      }
    }
    return { added, touched }
  }

  createPlainTextWorkbenchItem(
    rawText: string,
    customName: string,
    ext: string,
    smartFileName: boolean
  ): WorkbenchItem {
    const { fileName } = makeTextFileName(rawText, customName, ext, smartFileName)
    const bytes = new TextEncoder().encode(rawText)
    const scan = scanTextForSecrets(rawText)
    return {
      id: this.nextId('raw'),
      relativePath: fileName,
      bytes,
      isBinary: false,
      isMedia: false,
      isSensitive: isSensitivePath(fileName) || scan.matchCount > 0,
      mimeType: inferMimeFromPath(fileName),
      language: inferLanguageFromPath(fileName),
      textContent: rawText,
      snippetCount: 1,
      estimatedTokens: estimateTokens(rawText),
      secretMatchCount: scan.matchCount,
      secretRules: scan.rules
    }
  }

  removeItem(id: string): number {
    const removedIndex = this.items.findIndex((x) => x.id === id)
    if (removedIndex < 0) return -1
    this.items = this.items.filter((x) => x.id !== id)
    this.uncheckedIds.delete(id)
    this.lastArchiveSource = null
    return removedIndex
  }

  selectAll(): void {
    for (const it of this.items) this.uncheckedIds.delete(it.id)
  }

  invertSelection(): void {
    for (const it of this.items) {
      if (this.uncheckedIds.has(it.id)) this.uncheckedIds.delete(it.id)
      else this.uncheckedIds.add(it.id)
    }
  }

  excludeSensitive(): void {
    for (const it of this.items) {
      if (it.isSensitive) this.uncheckedIds.add(it.id)
    }
  }

  clear(): void {
    this.items = []
    this.uncheckedIds.clear()
    this.lastArchiveSource = null
  }

  restoreSnapshot(snapshot: {
    items: readonly WorkbenchItem[]
    uncheckedIds: Iterable<string>
    lastArchiveSource: WorkbenchArchiveSource | null
  }): void {
    this.items = [...snapshot.items]
    this.uncheckedIds.clear()
    for (const id of snapshot.uncheckedIds) {
      this.uncheckedIds.add(id)
    }
    this.lastArchiveSource = snapshot.lastArchiveSource
  }

  redactSecrets(): RedactWorkbenchSecretsResult {
    const encoder = new TextEncoder()
    let totalRedacted = 0
    let redactedFiles = 0
    for (const it of this.items) {
      if (it.isBinary || it.textContent === undefined || (it.secretMatchCount ?? 0) === 0) continue
      const res = redactSecretsInText(it.textContent)
      if (res.matchCount > 0) {
        totalRedacted += res.matchCount
        redactedFiles++
        const wasUnchecked = this.uncheckedIds.has(it.id)
        if (!it.originalBeforeRedaction) {
          it.originalBeforeRedaction = {
            textContent: it.textContent,
            bytes: it.bytes,
            estimatedTokens: it.estimatedTokens,
            secretMatchCount: it.secretMatchCount ?? 0,
            secretRules: [...(it.secretRules ?? [])],
            isSensitive: it.isSensitive,
            wasUnchecked
          }
        }
        it.textContent = res.redactedText
        it.bytes = encoder.encode(res.redactedText)
        it.estimatedTokens = estimateTokens(res.redactedText)
        it.secretMatchCount = 0
        it.secretRules = []
        it.isSensitive = isSensitivePath(it.relativePath)
        if (!it.isSensitive) {
          this.uncheckedIds.delete(it.id)
        }
      }
    }
    if (totalRedacted > 0) {
      this.lastArchiveSource = null
    }
    return { totalRedacted, redactedFiles }
  }

  undoRedactSecrets(): UndoRedactWorkbenchSecretsResult {
    let restoredFiles = 0
    for (const it of this.items) {
      const backup = it.originalBeforeRedaction
      if (!backup) continue
      it.textContent = backup.textContent
      it.bytes = backup.bytes
      it.estimatedTokens = backup.estimatedTokens
      it.secretMatchCount = backup.secretMatchCount
      it.secretRules = backup.secretRules
      it.isSensitive = backup.isSensitive
      if (backup.wasUnchecked) {
        this.uncheckedIds.add(it.id)
      }
      it.originalBeforeRedaction = undefined
      restoredFiles++
    }
    if (restoredFiles > 0) {
      this.lastArchiveSource = null
    }
    return { restoredFiles }
  }

  canReuseRawZip(restoreMode: RestoreMode): boolean {
    const chosen = this.getChosenItems()
    return (
      restoreMode === 'zip' &&
      this.lastArchiveSource !== null &&
      chosen.length === this.lastArchiveSource.initialCount &&
      this.items.length === this.lastArchiveSource.initialCount
    )
  }
}
