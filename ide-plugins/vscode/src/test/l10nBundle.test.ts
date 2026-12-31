import assert from 'node:assert/strict'
import * as fs from 'node:fs'
import * as path from 'node:path'
import test from 'node:test'
import { RELAY_PIPE_ERROR_CODES } from '../relayPipeClient'
import { formatRelayPipeError, type RelayPipeTranslator } from '../relayPipeMessages'

const CJK_REGEX = /[\u3400-\u9fff\uf900-\ufaff]/

function resolveL10nDir(): string {
  const candidates = [
    path.resolve(__dirname, '..', '..', 'ide-plugins', 'vscode', 'l10n'),
    path.resolve(__dirname, '..', '..', 'l10n'),
    path.resolve(process.cwd(), 'ide-plugins', 'vscode', 'l10n')
  ]
  for (const dir of candidates) {
    if (fs.existsSync(path.join(dir, 'bundle.l10n.json'))) {
      return dir
    }
  }
  throw new Error(`Could not locate VS Code l10n directory from ${__dirname} or ${process.cwd()}`)
}

function loadBundle(fileName: string): Record<string, string> {
  const filePath = path.join(resolveL10nDir(), fileName)
  return JSON.parse(fs.readFileSync(filePath, 'utf8')) as Record<string, string>
}

function createBundleTranslator(bundle: Record<string, string>, bundleName: string): RelayPipeTranslator {
  return (message: string, ...args: Array<string | number | boolean>): string => {
    const template = bundle[message]
    assert.equal(typeof template, 'string', `Missing key "${message}" in ${bundleName}`)
    assert.ok(template.trim().length > 0, `Empty value for key "${message}" in ${bundleName}`)
    return template.replace(/\{(\d+)\}/g, (_match, index) => String(args[Number(index)] ?? ''))
  }
}

test('VS Code l10n bundles have exact key parity and no CJK or clip-relay.exe in English', () => {
  const enBundle = loadBundle('bundle.l10n.json')
  const zhBundle = loadBundle('bundle.l10n.zh-cn.json')

  const enKeys = Object.keys(enBundle).sort()
  const zhKeys = Object.keys(zhBundle).sort()
  assert.deepEqual(zhKeys, enKeys, 'English and Simplified Chinese l10n bundles must have identical keys')

  for (const key of enKeys) {
    const enVal = enBundle[key]
    const zhVal = zhBundle[key]
    assert.ok(enVal.trim().length > 0, `English l10n value for "${key}" must not be empty`)
    assert.ok(zhVal.trim().length > 0, `Chinese l10n value for "${key}" must not be empty`)
    assert.equal(CJK_REGEX.test(key), false, `Bundle key "${key}" must not contain CJK characters`)
    assert.equal(CJK_REGEX.test(enVal), false, `English l10n value for "${key}" must not contain CJK characters`)
    assert.equal(
      enVal.toLowerCase().includes('clip-relay.exe'),
      false,
      `English l10n value for "${key}" must not reference clip-relay.exe`
    )
    assert.equal(
      zhVal.toLowerCase().includes('clip-relay.exe'),
      false,
      `Chinese l10n value for "${key}" must not reference clip-relay.exe`
    )
  }
})

test('formatRelayPipeError resolves every RelayPipeErrorCode in English and Simplified Chinese bundles', () => {
  const enBundle = loadBundle('bundle.l10n.json')
  const zhBundle = loadBundle('bundle.l10n.zh-cn.json')
  const tEn = createBundleTranslator(enBundle, 'bundle.l10n.json')
  const tZh = createBundleTranslator(zhBundle, 'bundle.l10n.zh-cn.json')

  const detailCodes = new Set(['SPAWN_FAILED', 'INGEST_FAILED', 'TRANSPORT_ERROR'])

  for (const errorCode of RELAY_PIPE_ERROR_CODES) {
    const enWithoutDetail = formatRelayPipeError({ errorCode }, tEn)
    const zhWithoutDetail = formatRelayPipeError({ errorCode }, tZh)
    assert.ok(enWithoutDetail.trim().length > 0, `English message for ${errorCode} must be non-empty`)
    assert.ok(zhWithoutDetail.trim().length > 0, `Chinese message for ${errorCode} must be non-empty`)
    assert.equal(CJK_REGEX.test(enWithoutDetail), false, `English message for ${errorCode} must not contain CJK`)
    assert.equal(enWithoutDetail.toLowerCase().includes('clip-relay.exe'), false)
    assert.equal(zhWithoutDetail.toLowerCase().includes('clip-relay.exe'), false)

    const enWithDetail = formatRelayPipeError({ errorCode, errorDetail: 'raw-detail-42' }, tEn)
    const zhWithDetail = formatRelayPipeError({ errorCode, errorDetail: 'raw-detail-42' }, tZh)
    if (detailCodes.has(errorCode)) {
      assert.ok(enWithDetail.includes('raw-detail-42'), `English ${errorCode} must preserve errorDetail`)
      assert.ok(zhWithDetail.includes('raw-detail-42'), `Chinese ${errorCode} must preserve errorDetail`)
    }
  }

  const enFallback = formatRelayPipeError({}, tEn)
  const zhFallback = formatRelayPipeError({}, tZh)
  assert.ok(enFallback.trim().length > 0)
  assert.ok(zhFallback.trim().length > 0)
  assert.equal(CJK_REGEX.test(enFallback), false)
})
