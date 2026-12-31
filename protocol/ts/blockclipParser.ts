import { scanTextForSecrets } from './secretScanner'

export interface ParsedBlockFile {
  relativePath: string
  lineRange?: string
  language: string
  content: string
  isBinary: boolean
}

export interface MergedBlockFile {
  relativePath: string
  language: string
  content: string
  isBinary: boolean
  isSensitive: boolean
  snippetCount: number
  secretMatchCount?: number
  secretRules?: string[]
}

export interface BlockClipProbeResult {
  match: boolean
  estimatedFiles: number
}

export const FILE_HEADER_REGEX = /^File:\s*(.+?)(?:\s*\((lines?\s*[\d\s,-]+)\))?\s*$/i
export const FENCE_START_REGEX = /^ {0,3}(`{3,}|~{3,})([^\r\n]*)$/
export const SINGLE_FILE_INTERCEPT_MIN_CHARS = 4096

const HASH_COMMENT_EXACT = new Set([
  'dockerfile',
  'makefile',
  'gnumakefile',
  'jenkinsfile',
  '.gitignore',
  '.dockerignore',
  '.env'
])

const HASH_COMMENT_LANGS = new Set([
  'py',
  'pyi',
  'python',
  'sh',
  'bash',
  'zsh',
  'fish',
  'shell',
  'yaml',
  'yml',
  'rb',
  'ruby',
  'pl',
  'perl',
  'r',
  'toml',
  'ini',
  'conf',
  'cfg',
  'properties',
  'ps1',
  'powershell',
  'tf',
  'hcl',
  'dockerfile',
  'makefile'
])

const HTML_COMMENT_LANGS = new Set(['html', 'htm', 'xml', 'svg', 'vue', 'svelte', 'md', 'markdown'])
const DASH_COMMENT_LANGS = new Set(['sql', 'lua', 'hs', 'haskell', 'elm'])
const BLOCK_COMMENT_LANGS = new Set(['css', 'scss', 'less'])

const CODE_SOURCE_EXTS = new Set([
  'ts',
  'tsx',
  'js',
  'jsx',
  'mjs',
  'cjs',
  'py',
  'pyi',
  'java',
  'kt',
  'kts',
  'go',
  'rs',
  'c',
  'cc',
  'cpp',
  'cxx',
  'h',
  'hh',
  'hpp',
  'cs',
  'php',
  'rb',
  'swift',
  'scala',
  'dart',
  'vue',
  'svelte',
  'astro',
  'css',
  'scss',
  'sass',
  'less',
  'html',
  'htm',
  'md',
  'markdown',
  'sql'
])

export function matchFenceStart(line: string | null | undefined): {
  fenceChar: string
  fenceLen: number
  infoStr: string
} | null {
  if (!line) return null
  const m = line.match(FENCE_START_REGEX)
  if (!m) return null
  const fenceStr = m[1]
  const infoStr = (m[2] || '').trim()
  if (fenceStr[0] === '`' && infoStr.includes('`')) return null
  return { fenceChar: fenceStr[0], fenceLen: fenceStr.length, infoStr }
}

export function buildFenceEndRegex(fenceChar: string, fenceLen: number): RegExp {
  return new RegExp(`^ {0,3}${fenceChar}{${fenceLen},}\\s*$`)
}

export function normalizePath(filePath: string): string {
  if (!filePath) return ''
  let normalized = String(filePath).trim()
  if (
    normalized.length >= 2 &&
    normalized[0] === normalized[normalized.length - 1] &&
    (normalized[0] === '`' || normalized[0] === '"' || normalized[0] === "'")
  ) {
    normalized = normalized.slice(1, -1).trim()
  }
  normalized = normalized.replace(/\\/g, '/').replace(/^[a-zA-Z]:\/+/, '')
  const segments: string[] = []
  for (const rawSeg of normalized.split('/')) {
    const seg = rawSeg.trim()
    if (!seg || seg === '.') continue
    if (seg === '..') {
      if (segments.length > 0) segments.pop()
      continue
    }
    const cleaned = seg.replace(/[\p{Cc}<>:"|?*]/gu, '_')
    if (cleaned && cleaned !== '.' && cleaned !== '..') segments.push(cleaned)
  }
  return segments.join('/')
}

export function isSensitivePath(relativePath: string): boolean {
  const lower = relativePath.toLowerCase()
  const base = lower.split('/').pop() || ''
  if (/^\.env(\..+)?$/.test(base)) return !/\.(example|sample|template|dist)$/.test(base)
  if (/\.(pem|key|p12|pfx|jks|keystore|kdbx)$/.test(base)) return true
  if (/^(id_rsa|id_ed25519|id_ecdsa|id_dsa|\.npmrc|\.pypirc|\.netrc|\.htpasswd)$/.test(base)) return true
  if (
    /(secret|credential|private[_-]?key)/.test(base) &&
    !/(\.example|\.sample|\.template|\.mock|\.test\.|\.spec\.)/.test(base)
  ) {
    const dotIdx = base.lastIndexOf('.')
    const ext = dotIdx > 0 ? base.slice(dotIdx + 1) : ''
    if (!ext || !CODE_SOURCE_EXTS.has(ext)) return true
  }
  return false
}

export function getCommentBlock(relativePath: string, language: string, commentText: string): string {
  const baseName = (relativePath.split('/').pop() || '').toLowerCase()
  const dotIdx = baseName.lastIndexOf('.')
  const ext = dotIdx > 0 ? baseName.slice(dotIdx + 1) : ''
  const key = ext || (language || '').toLowerCase()

  if (
    HASH_COMMENT_EXACT.has(baseName) ||
    baseName.startsWith('dockerfile.') ||
    baseName.startsWith('.env.') ||
    HASH_COMMENT_LANGS.has(key)
  ) {
    return `# ==================== ${commentText} ====================`
  }
  if (HTML_COMMENT_LANGS.has(key)) return `<!-- ==================== ${commentText} ==================== -->`
  if (DASH_COMMENT_LANGS.has(key)) return `-- ==================== ${commentText} ====================`
  if (BLOCK_COMMENT_LANGS.has(key)) return `/* ==================== ${commentText} ==================== */`
  if (key === 'bat' || key === 'cmd') return `REM ==================== ${commentText} ====================`
  return `// ==================== ${commentText} ====================`
}

export function estimateBlockClipForChat(
  text: string,
  singleFileMinChars = SINGLE_FILE_INTERCEPT_MIN_CHARS
): BlockClipProbeResult {
  if (!text || text.length < 24) return { match: false, estimatedFiles: 0 }
  const sample = text.length > 65536 ? text.slice(0, 65536) : text
  if (!/file:/i.test(sample)) return { match: false, estimatedFiles: 0 }
  const clean = (sample.charCodeAt(0) === 0xfeff ? sample.slice(1) : sample).replace(/\r\n?/g, '\n')
  if (!/^ {0,3}(`{3,}|~{3,})/m.test(clean)) return { match: false, estimatedFiles: 0 }

  const lines = clean.split('\n')
  const uniquePaths = new Set<string>()
  let headerCount = 0
  let fencedHeaderCount = 0
  let hasPendingHeader = false
  let inFence = false
  let fenceEndRe: RegExp | null = null
  let firstNonEmptyLine: string | null = null

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]
    if (firstNonEmptyLine === null && line.trim() !== '') firstNonEmptyLine = line

    if (inFence) {
      if (fenceEndRe?.test(line)) {
        inFence = false
        fenceEndRe = null
      }
      continue
    }

    const fileMatch = line.match(FILE_HEADER_REGEX)
    if (fileMatch) {
      headerCount++
      hasPendingHeader = true
      const p = normalizePath(fileMatch[1])
      if (p) uniquePaths.add(p)
      continue
    }

    const fence = matchFenceStart(line)
    if (fence) {
      if (hasPendingHeader) {
        fencedHeaderCount++
        hasPendingHeader = false
      }
      inFence = true
      fenceEndRe = buildFenceEndRegex(fence.fenceChar, fence.fenceLen)
      continue
    }

    if (hasPendingHeader && line.trim() === '---') {
      let upcoming: string | null = null
      for (let j = i + 1; j < lines.length; j++) {
        if (lines[j].trim() !== '') {
          upcoming = lines[j]
          break
        }
      }
      if (!matchFenceStart(upcoming)) hasPendingHeader = false
    }
  }

  if (headerCount >= 2 && uniquePaths.size >= 1 && fencedHeaderCount >= 1) {
    return { match: true, estimatedFiles: uniquePaths.size }
  }

  if (
    headerCount === 1 &&
    uniquePaths.size === 1 &&
    fencedHeaderCount === 1 &&
    text.length >= singleFileMinChars &&
    firstNonEmptyLine &&
    FILE_HEADER_REGEX.test(firstNonEmptyLine)
  ) {
    return { match: true, estimatedFiles: 1 }
  }

  return { match: false, estimatedFiles: 0 }
}

export function parseBlockClipText(rawText: string): ParsedBlockFile[] {
  if (!rawText?.trim()) return []
  const normalizedText = rawText.replace(/^\uFEFF/, '').replace(/\r\n?/g, '\n')
  const lines = normalizedText.split('\n')
  const results: ParsedBlockFile[] = []

  let currentFile: {
    relativePath: string
    lineRange?: string
    language: string
    isBinary: boolean
    hasCodeBlock: boolean
  } | null = null
  let inCodeBlock = false
  let fenceEndRegex: RegExp | null = null
  let codeLines: string[] = []

  function finalizeCurrentFile(): void {
    if (!currentFile?.relativePath) {
      currentFile = null
      inCodeBlock = false
      fenceEndRegex = null
      codeLines = []
      return
    }
    const cleanPath = normalizePath(currentFile.relativePath)
    if (cleanPath) {
      results.push({
        relativePath: cleanPath,
        lineRange: currentFile.lineRange,
        language: currentFile.language || 'plaintext',
        content: codeLines.join('\n'),
        isBinary: Boolean(currentFile.isBinary)
      })
    }
    currentFile = null
    inCodeBlock = false
    fenceEndRegex = null
    codeLines = []
  }

  function nextNonEmptyLine(startIdx: number): string | null {
    for (let j = startIdx; j < lines.length; j++) {
      if (lines[j].trim() !== '') return lines[j]
    }
    return null
  }

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]
    if (inCodeBlock) {
      if (fenceEndRegex?.test(line)) finalizeCurrentFile()
      else codeLines.push(line)
      continue
    }

    const fileMatch = line.match(FILE_HEADER_REGEX)
    if (fileMatch) {
      if (currentFile) {
        if (!currentFile.hasCodeBlock) currentFile.isBinary = true
        finalizeCurrentFile()
      }
      currentFile = {
        relativePath: fileMatch[1].trim(),
        lineRange: fileMatch[2] ? fileMatch[2].trim() : undefined,
        language: 'plaintext',
        isBinary: false,
        hasCodeBlock: false
      }
      continue
    }

    if (currentFile) {
      const fence = matchFenceStart(line)
      if (fence) {
        fenceEndRegex = buildFenceEndRegex(fence.fenceChar, fence.fenceLen)
        const langToken = fence.infoStr ? fence.infoStr.split(/\s+/)[0] : 'plaintext'
        currentFile.language = langToken || 'plaintext'
        currentFile.hasCodeBlock = true
        inCodeBlock = true
        codeLines = []
        continue
      }
      const trimmedLine = line.trim()
      if (trimmedLine === '') {
        continue
      }
      if (trimmedLine === '---') {
        const upcoming = nextNonEmptyLine(i + 1)
        if (matchFenceStart(upcoming)) continue
        currentFile.isBinary = true
        finalizeCurrentFile()
        continue
      }
      // Explicit binary placeholder lines produced by BlockClip/IDE exporters
      if (/^\[binary\b/i.test(trimmedLine) || /^>\s*\*\(binary\b/i.test(trimmedLine)) {
        currentFile.isBinary = true
        finalizeCurrentFile()
        continue
      }
      // Ordinary prose/log line between `File:` and any distant fence cancels the pending header
      currentFile = null
    } else {
      const strayFence = matchFenceStart(line)
      if (strayFence) {
        const endRe = buildFenceEndRegex(strayFence.fenceChar, strayFence.fenceLen)
        let closedAt = lines.length - 1
        for (let j = i + 1; j < lines.length; j++) {
          if (endRe.test(lines[j])) {
            closedAt = j
            break
          }
        }
        i = closedAt
      }
    }
  }

  if (currentFile) {
    if (!inCodeBlock && !currentFile.hasCodeBlock) currentFile.isBinary = true
    finalizeCurrentFile()
  }
  return results
}

export function mergeParsedFiles(files: ParsedBlockFile[]): MergedBlockFile[] {
  const fileMap = new Map<
    string,
    {
      language: string
      snippets: Array<{ lineRange?: string; content: string }>
      isBinary: boolean
    }
  >()

  for (const file of files) {
    const cleanPath = normalizePath(file.relativePath)
    if (!cleanPath) continue
    const existing = fileMap.get(cleanPath)
    if (!existing) {
      fileMap.set(cleanPath, {
        language: file.language || 'plaintext',
        snippets: [{ lineRange: file.lineRange, content: file.content }],
        isBinary: file.isBinary
      })
    } else {
      const isIncomingEmptyPlaceholder = file.isBinary && !file.content
      const isExistingEmptyPlaceholder = existing.isBinary && existing.snippets.every((s) => !s.content)
      if (isIncomingEmptyPlaceholder && !isExistingEmptyPlaceholder) {
        continue
      }
      if (isExistingEmptyPlaceholder && !isIncomingEmptyPlaceholder) {
        existing.snippets = [{ lineRange: file.lineRange, content: file.content }]
        existing.isBinary = false
      } else {
        existing.snippets.push({ lineRange: file.lineRange, content: file.content })
        if (!file.isBinary) existing.isBinary = false
      }
      if (existing.language === 'plaintext' && file.language && file.language !== 'plaintext') {
        existing.language = file.language
      }
    }
  }

  const merged: MergedBlockFile[] = []
  for (const [relativePath, entry] of fileMap.entries()) {
    let content: string
    if (entry.isBinary) {
      content = `[Binary file omitted: ${relativePath}]\n`
    } else if (entry.snippets.length === 1) {
      const only = entry.snippets[0]
      if (only.lineRange) {
        const header = getCommentBlock(relativePath, entry.language, `Snippet (${only.lineRange})`)
        content = `${header}\n${only.content}`
      } else {
        content = only.content
      }
    } else {
      content = entry.snippets
        .map((s, idx) => {
          const label = s.lineRange ? `Snippet #${idx + 1} (${s.lineRange})` : `Snippet #${idx + 1}`
          const header = getCommentBlock(relativePath, entry.language, label)
          return `${header}\n${s.content}`
        })
        .join('\n\n')
    }

    const secretScan = entry.isBinary ? { matchCount: 0, rules: [] as string[] } : scanTextForSecrets(content)
    const isSensitive = isSensitivePath(relativePath) || secretScan.matchCount > 0

    merged.push({
      relativePath,
      language: entry.language,
      content,
      isBinary: entry.isBinary,
      isSensitive,
      snippetCount: entry.snippets.length,
      secretMatchCount: secretScan.matchCount,
      secretRules: secretScan.rules
    })
  }
  return merged
}
