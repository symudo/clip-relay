export const MAX_SECRET_SCAN_BYTES = 512 * 1024

export interface SecretMatch {
  rule: string
  start: number
  end: number
}

export interface SecretScanResult {
  matchCount: number
  rules: string[]
  matches: SecretMatch[]
}

export interface RedactionResult {
  redactedText: string
  matchCount: number
  rules: string[]
}

const SAFE_PLACEHOLDER_MARKERS = [
  'example',
  'dummy',
  'sample',
  'placeholder',
  'changeme',
  'your_',
  'your-',
  'replace_me',
  'replace-me',
  'insert_',
  'insert-',
  'fake',
  'mock',
  'redacted',
  'todo',
  'xxxxxxxx',
  '00000000',
  '12345678',
  'abcdefgh'
]

const GENERIC_PLACEHOLDER_EXTRA = ['test', 'password', 'passwd', 'secret', 'token']

const SECRET_KEYWORDS = new Set([
  'api_key',
  'apikey',
  'api-key',
  'secret',
  'secret_key',
  'secret-key',
  'access_key',
  'access-key',
  'access_token',
  'access-token',
  'auth_token',
  'auth-token',
  'private_key',
  'private-key',
  'client_secret',
  'client-secret',
  'password',
  'passwd',
  'pwd',
  'token',
  'bearer_token',
  'bearer-token'
])

export function shannonEntropy(value: string): number {
  if (!value) return 0
  const counts = new Map<number, number>()
  const len = value.length
  for (let i = 0; i < len; i++) {
    const code = value.charCodeAt(i)
    counts.set(code, (counts.get(code) ?? 0) + 1)
  }
  let entropy = 0
  for (const count of counts.values()) {
    const p = count / len
    entropy -= p * Math.log2(p)
  }
  return entropy
}

function isSafePlaceholder(value: string, includeGenericWords: boolean): boolean {
  const lower = value.toLowerCase()
  if (lower.includes('[redacted:')) return true
  for (const marker of SAFE_PLACEHOLDER_MARKERS) {
    if (lower.includes(marker)) return true
  }
  if (includeGenericWords) {
    for (const marker of GENERIC_PLACEHOLDER_EXTRA) {
      if (lower.includes(marker)) return true
    }
  }
  return false
}

function countCharClasses(value: string): number {
  let hasLower = false
  let hasUpper = false
  let hasDigit = false
  let hasSymbol = false
  for (let i = 0; i < value.length; i++) {
    const c = value.charCodeAt(i)
    if (c >= 97 && c <= 122) hasLower = true
    else if (c >= 65 && c <= 90) hasUpper = true
    else if (c >= 48 && c <= 57) hasDigit = true
    else hasSymbol = true
  }
  return Number(hasLower) + Number(hasUpper) + Number(hasDigit) + Number(hasSymbol)
}

function isAsciiAlnum(ch: string | undefined): boolean {
  if (!ch) return false
  const c = ch.charCodeAt(0)
  return (c >= 48 && c <= 57) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122)
}

function isTokenChar(ch: string | undefined): boolean {
  if (!ch) return false
  return isAsciiAlnum(ch) || ch === '_' || ch === '-'
}

function isSecretIdentifier(rawIdent: string): boolean {
  const lower = rawIdent.toLowerCase()
  if (SECRET_KEYWORDS.has(lower)) return true
  for (const kw of SECRET_KEYWORDS) {
    if (lower.endsWith(`_${kw}`) || lower.endsWith(`-${kw}`)) return true
  }
  // CamelCase suffixes like apiKey, clientSecret, accessToken, authToken
  if (/(?:apikey|secret|accesstoken|authtoken|privatekey|password|passwd|bearertoken)$/.test(lower)) {
    return true
  }
  return false
}

interface CandidateMatch extends SecretMatch {
  priority: number
}

function collectPatternMatches(
  text: string,
  rule: string,
  priority: number,
  regex: RegExp,
  opts: {
    groupIndex?: number
    boundaryMode?: 'alnum' | 'left-alnum' | 'token' | 'none'
    validate?: (matched: string) => boolean
  } = {},
  out: CandidateMatch[]
): void {
  regex.lastIndex = 0
  for (let m = regex.exec(text); m !== null; m = regex.exec(text)) {
    const full = m[0]
    const groupIdx = opts.groupIndex ?? 0
    const captured = groupIdx === 0 ? full : (m[groupIdx] ?? '')
    if (!captured) continue
    const relOffset = groupIdx === 0 ? 0 : full.lastIndexOf(captured)
    if (relOffset < 0) continue
    const start = m.index + relOffset
    const end = start + captured.length

    if (opts.boundaryMode === 'alnum') {
      if (isAsciiAlnum(text[m.index - 1]) || isAsciiAlnum(text[m.index + full.length])) continue
    } else if (opts.boundaryMode === 'left-alnum') {
      if (isAsciiAlnum(text[m.index - 1])) continue
    } else if (opts.boundaryMode === 'token') {
      if (isTokenChar(text[m.index - 1]) || isTokenChar(text[m.index + full.length])) continue
    }

    if (opts.validate && !opts.validate(captured)) continue
    out.push({ rule, start, end, priority })
  }
}

function resolveOverlaps(candidates: CandidateMatch[]): SecretMatch[] {
  if (candidates.length === 0) return []
  candidates.sort((a, b) => {
    if (a.priority !== b.priority) return a.priority - b.priority
    if (a.start !== b.start) return a.start - b.start
    return b.end - a.end
  })
  const accepted: SecretMatch[] = []
  for (const cand of candidates) {
    let overlaps = false
    for (const acc of accepted) {
      if (cand.start < acc.end && cand.end > acc.start) {
        overlaps = true
        break
      }
    }
    if (!overlaps) {
      accepted.push({ rule: cand.rule, start: cand.start, end: cand.end })
    }
  }
  accepted.sort((a, b) => a.start - b.start)
  return accepted
}

function countDigits(value: string): number {
  let digits = 0
  for (let i = 0; i < value.length; i++) {
    const c = value.charCodeAt(i)
    if (c >= 48 && c <= 57) digits++
  }
  return digits
}

function exceedsUtf8ByteLimit(text: string, limit: number): boolean {
  if (text.length > limit) return true
  let bytes = 0
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i)
    if (c < 0x80) {
      bytes += 1
    } else if (c < 0x800) {
      bytes += 2
    } else if (c >= 0xd800 && c <= 0xdbff && i + 1 < text.length) {
      const next = text.charCodeAt(i + 1)
      if (next >= 0xdc00 && next <= 0xdfff) {
        bytes += 4
        i++
      } else {
        bytes += 3
      }
    } else {
      bytes += 3
    }
    if (bytes > limit) return true
  }
  return false
}

function isValidOpenAiKey(full: string): boolean {
  if (full.startsWith('sk-ant-')) return false
  for (const prefix of ['sk-proj-', 'sk-svcacct-', 'sk-admin-']) {
    if (full.startsWith(prefix)) {
      const body = full.slice(prefix.length)
      return (
        body.length >= 20 &&
        !isSafePlaceholder(body, false) &&
        countCharClasses(body) >= 2 &&
        shannonEntropy(body) >= 3.2
      )
    }
  }
  const body = full.slice(3)
  if (isSafePlaceholder(body, false)) return false
  if (full.includes('T3BlbkFJ') && full.length >= 51) return true
  if (body.length >= 32 && /^[0-9A-Za-z]+$/.test(body)) {
    let hasLower = false
    let hasUpper = false
    let hasDigit = false
    for (let i = 0; i < body.length; i++) {
      const c = body.charCodeAt(i)
      if (c >= 97 && c <= 122) hasLower = true
      else if (c >= 65 && c <= 90) hasUpper = true
      else if (c >= 48 && c <= 57) hasDigit = true
    }
    return hasLower && hasUpper && hasDigit && shannonEntropy(body) >= 3.8
  }
  return false
}

function isHighEntropyGenericSecret(val: string): boolean {
  if (
    val.startsWith('http://') ||
    val.startsWith('https://') ||
    val.startsWith('/') ||
    val.startsWith('./') ||
    val.startsWith('../') ||
    isSafePlaceholder(val, true)
  ) {
    return false
  }
  const digits = countDigits(val)
  if (val.length >= 32 && /^[0-9a-fA-F]+$/.test(val)) {
    return digits >= 2 && digits < val.length && shannonEntropy(val) >= 3.5
  }
  const classes = countCharClasses(val)
  const entropy = shannonEntropy(val)
  return (classes >= 3 && digits >= 2 && entropy >= 3.8) || (classes >= 2 && digits >= 4 && entropy >= 3.8)
}

function isPemHeaderMiddle(s: string): boolean {
  if (s.length > 32) return false
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i)
    const ok = (c >= 65 && c <= 90) || (c >= 48 && c <= 57) || c === 32
    if (!ok) return false
  }
  return true
}

function findNextPemTag(text: string, from: number, prefix: string): [number, number] | null {
  const SUFFIX = 'PRIVATE KEY-----'
  let offset = from
  while (offset < text.length) {
    const start = text.indexOf(prefix, offset)
    if (start < 0) return null
    const afterPrefix = start + prefix.length
    const searchEnd = Math.min(text.length, afterPrefix + 32 + SUFFIX.length)
    const relSuffix = text.slice(afterPrefix, searchEnd).indexOf(SUFFIX)
    if (relSuffix >= 0) {
      const middle = text.slice(afterPrefix, afterPrefix + relSuffix)
      if (isPemHeaderMiddle(middle)) {
        return [start, afterPrefix + relSuffix + SUFFIX.length]
      }
    }
    offset = afterPrefix
  }
  return null
}

function scanPemBlocks(text: string, out: CandidateMatch[]): void {
  let nextEnd = findNextPemTag(text, 0, '-----END ')
  if (!nextEnd) return
  let curBegin = findNextPemTag(text, 0, '-----BEGIN ')
  while (curBegin) {
    const [beginStart, beginEnd] = curBegin
    while (nextEnd && nextEnd[0] < beginEnd) {
      nextEnd = findNextPemTag(text, nextEnd[0] + '-----END '.length, '-----END ')
    }
    if (!nextEnd) break
    const [endStart, endFinish] = nextEnd
    const nextBegin = findNextPemTag(text, beginEnd, '-----BEGIN ')
    if (nextBegin && nextBegin[0] < endStart) {
      curBegin = nextBegin
      continue
    }
    if (endStart > beginEnd && endStart - beginEnd <= 16384) {
      out.push({
        rule: 'PRIVATE_KEY_BLOCK',
        start: beginStart,
        end: endFinish,
        priority: 1
      })
      curBegin = nextBegin && nextBegin[0] >= endFinish ? nextBegin : findNextPemTag(text, endFinish, '-----BEGIN ')
    } else {
      curBegin = nextBegin
    }
  }
}

function isAsciiAlphaOrUnderscore(code: number): boolean {
  return (code >= 65 && code <= 90) || (code >= 97 && code <= 122) || code === 95
}

function isAsciiWhitespaceCode(code: number): boolean {
  return code === 32 || code === 9 || code === 10 || code === 11 || code === 12 || code === 13
}

function scanGenericSecrets(text: string, out: CandidateMatch[]): void {
  const len = text.length
  let i = 0
  while (i < len) {
    const ch = text.charCodeAt(i)
    if (ch === 61 || ch === 58) {
      // Walk left over horizontal whitespace and optional closing quote around identifier
      let kEnd = i
      while (kEnd > 0 && (text.charCodeAt(kEnd - 1) === 32 || text.charCodeAt(kEnd - 1) === 9)) {
        kEnd--
      }
      if (kEnd > 0) {
        const q = text.charCodeAt(kEnd - 1)
        if (q === 34 || q === 39 || q === 96) {
          kEnd--
        }
      }
      let kStart = kEnd
      while (kStart > 0 && isTokenChar(text[kStart - 1])) {
        kStart--
      }
      const identLen = kEnd - kStart
      if (identLen >= 2 && identLen <= 49 && isAsciiAlphaOrUnderscore(text.charCodeAt(kStart))) {
        const ident = text.slice(kStart, kEnd)
        if (isSecretIdentifier(ident)) {
          let vPos = i + 1
          while (vPos < len && (text.charCodeAt(vPos) === 32 || text.charCodeAt(vPos) === 9)) {
            vPos++
          }
          if (vPos < len) {
            const quote = text.charCodeAt(vPos)
            if (quote === 34 || quote === 39 || quote === 96) {
              const valStart = vPos + 1
              let valEnd = valStart
              let valBytes = 0
              let valid = true
              while (valEnd < len && text.charCodeAt(valEnd) !== quote) {
                const c = text.charCodeAt(valEnd)
                if (isAsciiWhitespaceCode(c)) {
                  valid = false
                  break
                }
                if (c < 0x80) {
                  valBytes += 1
                  valEnd += 1
                } else if (c < 0x800) {
                  valBytes += 2
                  valEnd += 1
                } else if (c >= 0xd800 && c <= 0xdbff && valEnd + 1 < len) {
                  const next = text.charCodeAt(valEnd + 1)
                  if (next >= 0xdc00 && next <= 0xdfff) {
                    valBytes += 4
                    valEnd += 2
                  } else {
                    valBytes += 3
                    valEnd += 1
                  }
                } else {
                  valBytes += 3
                  valEnd += 1
                }
                if (valBytes > 256) {
                  valid = false
                  break
                }
              }
              if (valid && valEnd < len && text.charCodeAt(valEnd) === quote && valBytes >= 16 && valBytes <= 256) {
                const val = text.slice(valStart, valEnd)
                if (isHighEntropyGenericSecret(val)) {
                  out.push({
                    rule: 'GENERIC_SECRET',
                    start: valStart,
                    end: valEnd,
                    priority: 20
                  })
                  i = valEnd + 1
                  continue
                }
              }
            }
          }
        }
      }
    }
    i++
  }
}

export function scanTextForSecrets(text: string): SecretScanResult {
  if (!text || exceedsUtf8ByteLimit(text, MAX_SECRET_SCAN_BYTES)) {
    return { matchCount: 0, rules: [], matches: [] }
  }

  const candidates: CandidateMatch[] = []

  // 1. PEM Private Key Block (O(N) linear two-pointer scan — zero regex backtracking)
  scanPemBlocks(text, candidates)

  // 2. AWS Access Key ID
  collectPatternMatches(
    text,
    'AWS_ACCESS_KEY',
    2,
    /(?:AKIA|ASIA)[0-9A-Z]{16}/g,
    {
      boundaryMode: 'alnum',
      validate: (s) => !isSafePlaceholder(s.slice(4), false)
    },
    candidates
  )

  // 3. GCP API Key
  collectPatternMatches(
    text,
    'GCP_API_KEY',
    3,
    /AIza[0-9A-Za-z_-]{35}/g,
    {
      boundaryMode: 'token',
      validate: (s) => !isSafePlaceholder(s.slice(4), false)
    },
    candidates
  )

  // 4. GitHub Tokens (classic & fine-grained PAT)
  collectPatternMatches(
    text,
    'GITHUB_TOKEN',
    4,
    /(?:gh[pousr]_[0-9A-Za-z]{36}|github_pat_[0-9A-Za-z_]{22,82})/g,
    {
      boundaryMode: 'token',
      validate: (s) => {
        const body = s.startsWith('github_pat_') ? s.slice(11) : s.slice(4)
        return !isSafePlaceholder(body, false)
      }
    },
    candidates
  )

  // 5. GitLab PAT
  collectPatternMatches(
    text,
    'GITLAB_TOKEN',
    5,
    /glpat-[0-9A-Za-z_-]{20,}/g,
    {
      boundaryMode: 'token',
      validate: (s) => !isSafePlaceholder(s.slice(6), false)
    },
    candidates
  )

  // 6. Anthropic API Key (checked before OpenAI so sk-ant- is never misclassified)
  collectPatternMatches(
    text,
    'ANTHROPIC_API_KEY',
    6,
    /sk-ant-(?:api\d+-)?[0-9A-Za-z_-]{20,}/g,
    {
      boundaryMode: 'token',
      validate: (s) => !isSafePlaceholder(s.slice(7), false)
    },
    candidates
  )

  // 7. OpenAI API Key
  collectPatternMatches(
    text,
    'OPENAI_API_KEY',
    7,
    /sk-[0-9A-Za-z_-]{25,}/g,
    {
      boundaryMode: 'token',
      validate: (s) => isValidOpenAiKey(s)
    },
    candidates
  )

  // 8. Stripe Keys
  collectPatternMatches(
    text,
    'STRIPE_KEY',
    8,
    /(?:sk|rk)_(?:live|test)_[0-9A-Za-z]{16,}/g,
    {
      boundaryMode: 'token',
      validate: (s) => !isSafePlaceholder(s.slice(8), false)
    },
    candidates
  )

  // 9. Slack Tokens
  collectPatternMatches(
    text,
    'SLACK_TOKEN',
    9,
    /xox[baprs]-[0-9A-Za-z-]{10,}/g,
    {
      boundaryMode: 'token',
      validate: (s) => !isSafePlaceholder(s.slice(5), false)
    },
    candidates
  )

  // 10. Credentialed Database URLs
  collectPatternMatches(
    text,
    'DATABASE_URL',
    10,
    /(?:postgres|postgresql|mysql|mongodb\+srv|mongodb|redis|rediss|amqp|amqps):\/\/[^:\s/@"'`<>]+:([^@\s"'`/<>]+)@[^\s"'`<>]+/gi,
    {
      boundaryMode: 'left-alnum',
      validate: (fullUrl) => {
        const schemeEnd = fullUrl.indexOf('://')
        const atIdx = fullUrl.indexOf('@', schemeEnd + 3)
        if (schemeEnd < 0 || atIdx < 0) return false
        const userInfo = fullUrl.slice(schemeEnd + 3, atIdx)
        const colonIdx = userInfo.indexOf(':')
        if (colonIdx < 0) return false
        const password = userInfo.slice(colonIdx + 1)
        return password.length >= 4 && !isSafePlaceholder(password, true)
      }
    },
    candidates
  )

  // 11. Bearer Tokens (e.g. Authorization: Bearer <jwt-or-token>)
  collectPatternMatches(
    text,
    'BEARER_TOKEN',
    11,
    /\bBearer[ \t]+([A-Za-z0-9._~+/=-]{20,})/gi,
    {
      groupIndex: 1,
      boundaryMode: 'none',
      validate: (tok) => {
        if (isSafePlaceholder(tok, true)) return false
        const isJwt = tok.startsWith('eyJ') && tok.split('.').length === 3
        if (isJwt) return true
        return shannonEntropy(tok) >= 3.2 && countCharClasses(tok) >= 2
      }
    },
    candidates
  )

  // 12. Generic high-entropy quoted secrets next to secret keywords
  scanGenericSecrets(text, candidates)

  const matches = resolveOverlaps(candidates)
  const rules: string[] = []
  const seenRules = new Set<string>()
  for (const m of matches) {
    if (!seenRules.has(m.rule)) {
      seenRules.add(m.rule)
      rules.push(m.rule)
    }
  }

  return {
    matchCount: matches.length,
    rules,
    matches
  }
}

export function redactSecretsInText(text: string): RedactionResult {
  const scan = scanTextForSecrets(text)
  if (scan.matchCount === 0) {
    return { redactedText: text, matchCount: 0, rules: [] }
  }
  let out = ''
  let cursor = 0
  for (const m of scan.matches) {
    out += text.slice(cursor, m.start)
    out += `[REDACTED:${m.rule}]`
    cursor = m.end
  }
  out += text.slice(cursor)
  return {
    redactedText: out,
    matchCount: scan.matchCount,
    rules: scan.rules
  }
}
