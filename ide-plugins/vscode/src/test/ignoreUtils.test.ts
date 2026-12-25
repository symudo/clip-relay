import assert from 'node:assert'
import { describe, it } from 'node:test'
import ignore from 'ignore'
import { getRelativeSubpath, isIgnoredByScopes, type ScopedIgnore } from '../ignoreUtils'

describe('ignoreUtils', () => {
  it('computes relative subpath strictly without misclassifying names starting with ".."', () => {
    assert.strictEqual(getRelativeSubpath('/repo', '/repo/src/app.ts'), 'src/app.ts')
    assert.strictEqual(getRelativeSubpath('/repo', '/repo/..config/settings.json'), '..config/settings.json')
    assert.strictEqual(getRelativeSubpath('/repo', '/repo/..env.ts'), '..env.ts')
    assert.strictEqual(getRelativeSubpath('/repo', '/repo'), null)
    assert.strictEqual(getRelativeSubpath('/repo/sub', '/repo/other.ts'), null)
    assert.strictEqual(getRelativeSubpath('/repo/sub', '/repo'), null)
  })

  it('allows nested .gitignore negation rules to override outer ignore scopes', () => {
    const rootScope: ScopedIgnore = {
      baseDir: '/repo',
      ig: ignore().add(['*.log', 'generated/'])
    }
    const nestedScope: ScopedIgnore = {
      baseDir: '/repo/config',
      ig: ignore().add(['!important.log'])
    }

    assert.strictEqual(isIgnoredByScopes('/repo/debug.log', false, [rootScope]), true)
    assert.strictEqual(isIgnoredByScopes('/repo/config/debug.log', false, [rootScope, nestedScope]), true)
    assert.strictEqual(isIgnoredByScopes('/repo/config/important.log', false, [rootScope, nestedScope]), false)
    assert.strictEqual(isIgnoredByScopes('/repo/generated', true, [rootScope]), true)
  })

  it('still applies ignore rules to files or folders starting with ".."', () => {
    const rootScope: ScopedIgnore = {
      baseDir: '/repo',
      ig: ignore().add(['..cache/', '..secret.txt'])
    }

    assert.strictEqual(isIgnoredByScopes('/repo/..cache', true, [rootScope]), true)
    assert.strictEqual(isIgnoredByScopes('/repo/..secret.txt', false, [rootScope]), true)
    assert.strictEqual(isIgnoredByScopes('/repo/..keep.txt', false, [rootScope]), false)
  })
})
