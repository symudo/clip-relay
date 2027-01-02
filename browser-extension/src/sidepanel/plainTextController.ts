import { isSensitivePath } from '../../../protocol/ts/blockclipParser'
import { makeTextFileName } from '../../../protocol/ts/fileNaming'
import { redactSecretsInText, scanTextForSecrets } from '../../../protocol/ts/secretScanner'
import { estimateTokens } from '../../../protocol/ts/tokenEstimator'
import { inferLanguageFromPath, inferMimeFromPath } from '../../../protocol/ts/zipReader'

export type PlainTextSecretBannerKind = 'secrets_detected' | 'redacted' | 'hidden'

export interface PlainTextSecretBannerState {
  kind: PlainTextSecretBannerKind
  visible: boolean
  message: string
  showRedactButton: boolean
  showUndoButton: boolean
  matchCount: number
  rules: string[]
}

export interface PlainTextStateSnapshot {
  value: string
  beforeRedaction: string | null
  canUndo: boolean
}

export interface PlainTextRedactResult {
  changed: boolean
  matchCount: number
  rules: string[]
  value: string
  canUndo: boolean
}

export interface PlainTextUndoResult {
  restored: boolean
  value: string
}

export interface CreatePlainTextWorkbenchItemOptions {
  id: string
  rawText: string
  customName?: string
  defaultExt: string
  smartFileName: boolean
  now?: Date
}

export interface PlainTextWorkbenchItem {
  id: string
  relativePath: string
  bytes: Uint8Array
  isBinary: false
  isMedia: false
  isSensitive: boolean
  mimeType: string
  language: string
  textContent: string
  snippetCount: number
  estimatedTokens: number
  secretMatchCount: number
  secretRules: string[]
}

export function evaluatePlainTextSecretBanner(text: string, hasRedactionBackup: boolean): PlainTextSecretBannerState {
  const scan = scanTextForSecrets(text)
  if (scan.matchCount > 0) {
    const rulesLabel = scan.rules.slice(0, 3).join(', ')
    return {
      kind: 'secrets_detected',
      visible: true,
      message: `检测到 ${scan.matchCount} 处敏感密钥（${rulesLabel}）`,
      showRedactButton: true,
      showUndoButton: hasRedactionBackup,
      matchCount: scan.matchCount,
      rules: scan.rules
    }
  }

  if (hasRedactionBackup) {
    return {
      kind: 'redacted',
      visible: true,
      message: '已对发送副本一键脱敏（本地原件不受影响）',
      showRedactButton: false,
      showUndoButton: true,
      matchCount: 0,
      rules: []
    }
  }

  return {
    kind: 'hidden',
    visible: false,
    message: '',
    showRedactButton: false,
    showUndoButton: false,
    matchCount: 0,
    rules: []
  }
}

export function createPlainTextWorkbenchItem(options: CreatePlainTextWorkbenchItemOptions): PlainTextWorkbenchItem {
  const { id, rawText, customName = '', defaultExt, smartFileName, now } = options
  const { fileName } = makeTextFileName(rawText, customName, defaultExt, smartFileName, now)
  const bytes = new TextEncoder().encode(rawText)
  const scan = scanTextForSecrets(rawText)
  return {
    id,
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

export class PlainTextController {
  private value = ''
  private beforeRedaction: string | null = null

  getValue(): string {
    return this.value
  }

  getBeforeRedaction(): string | null {
    return this.beforeRedaction
  }

  hasRedactionBackup(): boolean {
    return this.beforeRedaction !== null
  }

  getSnapshot(): PlainTextStateSnapshot {
    return {
      value: this.value,
      beforeRedaction: this.beforeRedaction,
      canUndo: this.beforeRedaction !== null
    }
  }

  setValue(value: string): PlainTextStateSnapshot {
    this.beforeRedaction = null
    this.value = value
    return this.getSnapshot()
  }

  redact(currentValue?: string): PlainTextRedactResult {
    const source = currentValue ?? this.value
    const res = redactSecretsInText(source)
    if (res.matchCount === 0) {
      return {
        changed: false,
        matchCount: 0,
        rules: [],
        value: source,
        canUndo: this.beforeRedaction !== null
      }
    }
    if (this.beforeRedaction === null) {
      this.beforeRedaction = source
    }
    this.value = res.redactedText
    return {
      changed: true,
      matchCount: res.matchCount,
      rules: res.rules,
      value: this.value,
      canUndo: true
    }
  }

  undo(): PlainTextUndoResult {
    if (this.beforeRedaction === null) {
      return { restored: false, value: this.value }
    }
    const restoredValue = this.beforeRedaction
    this.value = restoredValue
    this.beforeRedaction = null
    return { restored: true, value: restoredValue }
  }

  getSecretBannerState(text?: string): PlainTextSecretBannerState {
    return evaluatePlainTextSecretBanner(text ?? this.value, this.beforeRedaction !== null)
  }
}
