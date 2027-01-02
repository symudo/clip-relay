import * as assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  createPlainTextWorkbenchItem,
  evaluatePlainTextSecretBanner,
  PlainTextController
} from '../browser-extension/src/sidepanel/plainTextController'

const SAMPLE_AWS_KEY = ['AKIA', '9X8Y7Z6W5V4U3T2S'].join('')
const SAMPLE_GITHUB_TOKEN = ['ghp_', '9kLmN2pQ5rS8tV1wX4yZ0aB3cD6eF9gH2jK4'].join('')
const SAMPLE_OPENAI_KEY = ['sk-proj-', '9kLmN2pQ5rS8tV1wX4yZ0aB3cD6eF9gH2jK4mN6p'].join('')
const SAMPLE_SLACK_TOKEN = ['xoxb-', '948271635042-8374629105832-aB3cD6eF9gH2jK4mN6pQ8rS0'].join('')

describe('Sidepanel PlainTextController', () => {
  it('tracks redaction backup, redacts secrets, and restores original text on undo', () => {
    const controller = new PlainTextController()
    const raw = `AWS_ACCESS_KEY_ID=${SAMPLE_AWS_KEY}\nGITHUB_TOKEN=${SAMPLE_GITHUB_TOKEN}`

    controller.setValue(raw)
    assert.equal(controller.getValue(), raw)
    assert.equal(controller.hasRedactionBackup(), false)

    const beforeBanner = controller.getSecretBannerState()
    assert.equal(beforeBanner.kind, 'secrets_detected')
    assert.equal(beforeBanner.visible, true)
    assert.equal(beforeBanner.showRedactButton, true)
    assert.equal(beforeBanner.showUndoButton, false)
    assert.equal(beforeBanner.matchCount, 2)
    assert.match(beforeBanner.message, /检测到 2 处敏感密钥/)

    const redacted = controller.redact()
    assert.equal(redacted.changed, true)
    assert.equal(redacted.matchCount, 2)
    assert.equal(redacted.canUndo, true)
    assert.notEqual(redacted.value, raw)
    assert.equal(redacted.value.includes(SAMPLE_AWS_KEY), false)
    assert.equal(redacted.value.includes(SAMPLE_GITHUB_TOKEN), false)
    assert.equal(controller.getBeforeRedaction(), raw)

    const afterBanner = controller.getSecretBannerState()
    assert.equal(afterBanner.kind, 'redacted')
    assert.equal(afterBanner.visible, true)
    assert.equal(afterBanner.showRedactButton, false)
    assert.equal(afterBanner.showUndoButton, true)
    assert.equal(afterBanner.message, '已对发送副本一键脱敏（本地原件不受影响）')

    const undone = controller.undo()
    assert.equal(undone.restored, true)
    assert.equal(undone.value, raw)
    assert.equal(controller.getValue(), raw)
    assert.equal(controller.getBeforeRedaction(), null)
    assert.equal(controller.hasRedactionBackup(), false)

    const afterUndoBanner = controller.getSecretBannerState()
    assert.equal(afterUndoBanner.kind, 'secrets_detected')
    assert.equal(afterUndoBanner.showRedactButton, true)
    assert.equal(afterUndoBanner.showUndoButton, false)
  })

  it('clears redaction backup on programmatic overwrites (setValue) and returns no-op on undo/clean redact', () => {
    const controller = new PlainTextController()
    const secretText = `token=${SAMPLE_GITHUB_TOKEN}`
    controller.setValue(secretText)
    assert.equal(controller.redact().changed, true)
    assert.equal(controller.hasRedactionBackup(), true)

    // Programmatic overwrite (e.g. clipboard load, clear, or manual edit) clears backup
    controller.setValue('plain non-sensitive notes')
    assert.equal(controller.getValue(), 'plain non-sensitive notes')
    assert.equal(controller.getBeforeRedaction(), null)
    assert.equal(controller.hasRedactionBackup(), false)

    // Undo after overwrite must be a no-op and never resurrect old redacted text
    const undoRes = controller.undo()
    assert.equal(undoRes.restored, false)
    assert.equal(undoRes.value, 'plain non-sensitive notes')

    // Redacting clean text is a no-op
    const redactClean = controller.redact()
    assert.equal(redactClean.changed, false)
    assert.equal(redactClean.matchCount, 0)
    assert.equal(redactClean.canUndo, false)

    const banner = controller.getSecretBannerState()
    assert.equal(banner.kind, 'hidden')
    assert.equal(banner.visible, false)
    assert.equal(banner.showRedactButton, false)
    assert.equal(banner.showUndoButton, false)
  })

  it('preserves original pre-redaction text across consecutive redact calls and evaluates mixed banner states', () => {
    const controller = new PlainTextController()
    const original = `AWS=${SAMPLE_AWS_KEY}`
    controller.setValue(original)
    const first = controller.redact()
    assert.equal(first.changed, true)
    assert.equal(controller.getBeforeRedaction(), original)

    // Simulate a second redact pass against updated text that introduces another secret
    const withNewSecret = `${first.value}\nGH=${SAMPLE_GITHUB_TOKEN}`
    const mixedBanner = controller.getSecretBannerState(withNewSecret)
    assert.equal(mixedBanner.kind, 'secrets_detected')
    assert.equal(mixedBanner.visible, true)
    assert.equal(mixedBanner.showRedactButton, true)
    assert.equal(mixedBanner.showUndoButton, true)

    const second = controller.redact(withNewSecret)
    assert.equal(second.changed, true)
    // Original backup must still be preserved rather than overwritten by intermediate text
    assert.equal(controller.getBeforeRedaction(), original)
    assert.equal(controller.undo().value, original)
  })

  it('caps secret banner rule summary to at most 3 rule names', () => {
    const multiSecret = [
      `AWS=${SAMPLE_AWS_KEY}`,
      `GH=${SAMPLE_GITHUB_TOKEN}`,
      `OPENAI=${SAMPLE_OPENAI_KEY}`,
      `SLACK=${SAMPLE_SLACK_TOKEN}`
    ].join('\n')

    const banner = evaluatePlainTextSecretBanner(multiSecret, false)
    assert.equal(banner.kind, 'secrets_detected')
    assert.ok(banner.rules.length >= 4, `expected at least 4 distinct rules, got ${banner.rules.length}`)
    const match = banner.message.match(/（([^）]+)）/)
    assert.ok(match, 'expected rule list in parentheses')
    const listedRules = match[1].split(', ')
    assert.equal(listedRules.length, 3)
  })

  it('creates plain-text workbench items with secret scanning and isolates local library export from paste-box state', () => {
    const controller = new PlainTextController()
    const activePasteRaw = `active_secret=${SAMPLE_AWS_KEY}`
    controller.setValue(activePasteRaw)
    const redactedActive = controller.redact()
    assert.equal(redactedActive.changed, true)

    const fixedNow = new Date(2026, 0, 15, 10, 20, 30)

    // Simulate local library plain-text export with a URL title and secret content
    const libraryItem = createPlainTextWorkbenchItem({
      id: 'raw_1',
      rawText: `export GITHUB_TOKEN=${SAMPLE_GITHUB_TOKEN}\n`,
      customName: 'https://example.com',
      defaultExt: '.txt',
      smartFileName: true,
      now: fixedNow
    })

    assert.equal(libraryItem.id, 'raw_1')
    assert.equal(libraryItem.relativePath, 'https___example.com.txt')
    assert.equal(libraryItem.isBinary, false)
    assert.equal(libraryItem.isMedia, false)
    assert.equal(libraryItem.isSensitive, true)
    assert.equal(libraryItem.secretMatchCount, 1)
    assert.ok(libraryItem.secretRules.length >= 1)
    assert.equal(libraryItem.mimeType, 'text/plain')
    assert.equal(libraryItem.snippetCount, 1)
    assert.ok(libraryItem.estimatedTokens > 0)
    assert.equal(new TextDecoder().decode(libraryItem.bytes), libraryItem.textContent)

    // Active paste-box state and redaction backup must remain completely untouched
    assert.equal(controller.getValue(), redactedActive.value)
    assert.equal(controller.getBeforeRedaction(), activePasteRaw)
    assert.equal(controller.hasRedactionBackup(), true)

    // Also verify clean code item with recognized extension
    const cleanCodeItem = createPlainTextWorkbenchItem({
      id: 'raw_2',
      rawText: 'console.log("hello")\n',
      customName: 'snippet.ts',
      defaultExt: '.txt',
      smartFileName: true,
      now: fixedNow
    })
    assert.equal(cleanCodeItem.relativePath, 'snippet.ts')
    assert.equal(cleanCodeItem.isSensitive, false)
    assert.equal(cleanCodeItem.secretMatchCount, 0)
    assert.deepEqual(cleanCodeItem.secretRules, [])
    assert.equal(cleanCodeItem.language, 'typescript')
  })
})
