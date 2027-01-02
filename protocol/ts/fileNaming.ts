const ILLEGAL_NAME_CHARS = /[\\/:*?"<>|\p{Cc}]/gu
const EXTENSION_TOKEN_RE = /^[A-Za-z][A-Za-z0-9]{0,7}$/
const PURE_EXT_RE = /^\s*\.([A-Za-z][A-Za-z0-9]{0,7})\s*$/

let lastStamp = ''
let sameSecondSeq = 0

export const SUPPORTED_TEXT_EXTS = ['.txt', '.md', '.json', '.csv', '.py', '.log'] as const

export function utf8ByteLength(str: string): number {
  if (!str) return 0
  let bytes = 0
  for (let i = 0, n = str.length; i < n; i++) {
    const c = str.charCodeAt(i)
    if (c < 0x80) {
      bytes += 1
    } else if (c < 0x800) {
      bytes += 2
    } else if (c >= 0xd800 && c <= 0xdbff && i + 1 < n) {
      const next = str.charCodeAt(i + 1)
      if (next >= 0xdc00 && next <= 0xdfff) {
        bytes += 4
        i++
      } else {
        bytes += 3
      }
    } else {
      bytes += 3
    }
  }
  return bytes
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B'
  const k = 1024
  const sizes = ['B', 'KB', 'MB', 'GB', 'TB']
  const i = Math.min(Math.floor(Math.log(bytes) / Math.log(k)), sizes.length - 1)
  return `${Number.parseFloat((bytes / k ** i).toFixed(2))} ${sizes[i]}`
}

export function sanitizeBaseName(raw: string): string {
  const cleaned = String(raw || '')
    .replace(ILLEGAL_NAME_CHARS, '_')
    .replace(/\s+/g, ' ')
    .replace(/^[.\s_]+|[.\s_]+$/g, '')
  return Array.from(cleaned).slice(0, 80).join('')
}

/**
 * Common web/domain TLDs that should not be mistaken for file extensions when
 * naming snippets derived from URLs or hostnames (e.g. `https://example.com`,
 * `docs.io`, `app.vercel.app`). Deliberately omits TLDs that collide with
 * common code or text file extensions (e.g. `.rs`, `.py`, `.go`, `.sh`, `.md`,
 * `.cc`, `.pl`, `.ml`, `.in`, `.am`, `.ac`, `.pro`, `.run`, `.ly`).
 */
export const NON_FILE_EXTENSION_TLDS: ReadonlySet<string> = new Set([
  'com',
  'org',
  'net',
  'edu',
  'gov',
  'mil',
  'int',
  'io',
  'dev',
  'app',
  'xyz',
  'info',
  'biz',
  'site',
  'online',
  'store',
  'tech',
  'cloud',
  'page',
  'link',
  'live',
  'news',
  'blog',
  'wiki',
  'chat',
  'cn',
  'uk',
  'jp',
  'co',
  'tv',
  'eu',
  'ca',
  'kr',
  'tw',
  'hk',
  'sg',
  'top',
  'vip',
  'icu',
  'gg'
])

export function hasRealExtension(name: string): boolean {
  const dotIdx = name.lastIndexOf('.')
  if (dotIdx <= 0 || dotIdx === name.length - 1) return false
  const ext = name.slice(dotIdx + 1)
  if (!EXTENSION_TOKEN_RE.test(ext)) return false
  return !NON_FILE_EXTENSION_TLDS.has(ext.toLowerCase())
}

export function getMimeType(fileName: string): string {
  const lower = fileName.toLowerCase()
  if (lower.endsWith('.zip')) return 'application/zip'
  if (lower.endsWith('.md') || lower.endsWith('.markdown')) return 'text/markdown'
  if (lower.endsWith('.json')) return 'application/json'
  if (lower.endsWith('.csv')) return 'text/csv'
  if (lower.endsWith('.py')) return 'text/x-python'
  if (lower.endsWith('.html') || lower.endsWith('.htm')) return 'text/html'
  if (lower.endsWith('.png')) return 'image/png'
  if (lower.endsWith('.jpg') || lower.endsWith('.jpeg')) return 'image/jpeg'
  if (lower.endsWith('.webp')) return 'image/webp'
  if (lower.endsWith('.gif')) return 'image/gif'
  if (lower.endsWith('.svg')) return 'image/svg+xml'
  if (lower.endsWith('.bmp')) return 'image/bmp'
  if (lower.endsWith('.pdf')) return 'application/pdf'
  if (lower.endsWith('.docx')) return 'application/vnd.openxmlformats-officedocument.wordprocessingml.document'
  if (lower.endsWith('.xlsx')) return 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet'
  if (lower.endsWith('.pptx')) return 'application/vnd.openxmlformats-officedocument.presentationml.presentation'
  return 'text/plain'
}

function nextTimeStamps(now = new Date()): { stamp: string; timeStem: string; suffix: string } {
  const p = (n: number) => String(n).padStart(2, '0')
  const stamp = `${now.getFullYear()}${p(now.getMonth() + 1)}${p(now.getDate())}_${p(now.getHours())}${p(now.getMinutes())}${p(now.getSeconds())}`
  const shortStamp = `${p(now.getHours())}${p(now.getMinutes())}${p(now.getSeconds())}`
  if (stamp === lastStamp) {
    sameSecondSeq += 1
  } else {
    lastStamp = stamp
    sameSecondSeq = 1
  }
  const suffix = sameSecondSeq > 1 ? `_${sameSecondSeq}` : ''
  return { stamp, timeStem: `${shortStamp}${suffix}`, suffix }
}

export function makeTextFileName(
  text = '',
  customName = '',
  defaultExt = '.txt',
  smartName = true,
  now = new Date()
): { fileName: string; timeStem: string } {
  const { stamp, timeStem, suffix } = nextTimeStamps(now)
  const rawName = String(customName || '')
  const pureExtMatch = rawName.match(PURE_EXT_RE)
  let effectiveExt = defaultExt.startsWith('.') ? defaultExt : `.${defaultExt}`
  if (pureExtMatch) effectiveExt = `.${pureExtMatch[1].toLowerCase()}`

  let base = pureExtMatch ? '' : sanitizeBaseName(rawName)
  if (!base && smartName && text) {
    const headChunk = text.slice(0, 1024)
    const firstLineMatch = headChunk.match(/[^\r\n\s][^\r\n]*/)
    const firstLine = firstLineMatch ? firstLineMatch[0].trim() : ''
    const cleanTitle = sanitizeBaseName(firstLine.replace(/[#\s]+/g, '_'))
    const safeTitle = Array.from(cleanTitle).slice(0, 12).join('')
    if (safeTitle) {
      base = `${safeTitle}_${timeStem}`
    }
  }

  if (!base) {
    base = `paste_${stamp}${suffix}`
  }

  if (!hasRealExtension(base)) {
    base += effectiveExt
  }

  return { fileName: base, timeStem }
}

export function inferArchiveFileName(
  paths: string[],
  ext: '.zip' | '.md',
  customName = '',
  workspaceName = '',
  now = new Date()
): { fileName: string; timeStem: string } {
  const { timeStem } = nextTimeStamps(now)
  const cleanCustom = sanitizeBaseName(customName)
  if (cleanCustom) {
    const stripped = cleanCustom.replace(/\.(zip|md)$/i, '') || cleanCustom
    return { fileName: `${stripped}${ext}`, timeStem }
  }

  const cleanWs = sanitizeBaseName(workspaceName)
  if (cleanWs) {
    return { fileName: `${cleanWs}_${timeStem}${ext}`, timeStem }
  }

  if (paths.length === 1) {
    const base = sanitizeBaseName((paths[0].split('/').pop() || 'code').replace(/\.[^.]+$/, ''))
    if (base) return { fileName: `${base}_${timeStem}${ext}`, timeStem }
  }

  const firstSegments = new Set(paths.map((p) => p.split('/')[0]).filter(Boolean))
  if (firstSegments.size === 1) {
    const root = sanitizeBaseName(Array.from(firstSegments)[0])
    if (root) return { fileName: `${root}_${timeStem}${ext}`, timeStem }
  }

  return { fileName: `blockclip_${timeStem}${ext}`, timeStem }
}
