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
    boundaryMode?: 'alnum' | 'token' | 'none'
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

export function scanTextForSecrets(text: string): SecretScanResult {
  if (!text || text.length > MAX_SECRET_SCAN_BYTES) {
    return { matchCount: 0, rules: [], matches: [] }
  }

  const candidates: CandidateMatch[] = []

  // 1. PEM Private Key Block
  collectPatternMatches(
    text,
    'PRIVATE_KEY_BLOCK',
    1,
    /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]{1,16384}?-----END [A-Z0-9 ]*PRIVATE KEY-----/g,
    { boundaryMode: 'none' },
    candidates
  )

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
    /(?:sk-proj-[0-9A-Za-z_-]{20,}|sk-[0-9A-Za-z]{20,}T3BlbkFJ[0-9A-Za-z]{20,}|sk-[0-9A-Za-z_-]{32,})/g,
    {
      boundaryMode: 'token',
      validate: (s) => !s.startsWith('sk-ant-') && !isSafePlaceholder(s.slice(3), false)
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
      boundaryMode: 'none',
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
  const genericRe = /["'`]?([A-Za-z_][A-Za-z0-9_-]{1,48})["'`]?[ \t]*[:=][ \t]*(["'`])([^"'`\r\n\s]{16,256})\2/g
  for (let gm = genericRe.exec(text); gm !== null; gm = genericRe.exec(text)) {
    const keyName = gm[1]
    const val = gm[3]
    if (!isSecretIdentifier(keyName)) continue
    if (val.startsWith('http://') || val.startsWith('https://') || val.startsWith('/')) continue
    if (isSafePlaceholder(val, true)) continue
    if (countCharClasses(val) < 2) continue
    if (shannonEntropy(val) < 3.5) continue
    const valStart = gm.index + gm[0].lastIndexOf(val)
    const valEnd = valStart + val.length
    candidates.push({
      rule: 'GENERIC_SECRET',
      start: valStart,
      end: valEnd,
      priority: 20
    })
  }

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
