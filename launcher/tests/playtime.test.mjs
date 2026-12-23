import assert from 'node:assert/strict'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import ts from 'typescript'
import { launcherScript, statements } from './launcher-source.mjs'
import { LAUNCHER_LANGUAGES } from '../src/i18n.ts'

const names = ['playtimeLabel', 'refreshPlaytime', 'resetPlaytime', 'isBusyProcess']
const functions = statements.filter(node => ts.isFunctionDeclaration(node) && names.includes(node.name?.text))
const source = launcherScript('let playtimeRequest = 0\n' + functions.map(node => node.getText().replace(/^export /, '')).join('\n'))

function fixture() {
  const calls = []
  const label = { isConnected: true }
  const app = {
    calls, label, el: () => label, getLanguage: () => 'en',
    t: (text, arg) => text.replace('{0}', arg), tx: String,
    invoke: async command => { calls.push(command) },
    setNotice: text => { app.error = text }, flashSaved: text => { app.flash = text },
  }
  runInNewContext(source, app)
  return app
}

test('Saves hides partial minutes and formats whole hours and minutes in every launcher locale', async () => {
  const app = fixture()
  for (const value of [null, -1, 0, 59, NaN]) assert.equal(app.playtimeLabel(value), '')
  for (const [code] of LAUNCHER_LANGUAGES) {
    if (code === 'auto') continue
    app.getLanguage = () => code
    const fmt = (n, unit) => new Intl.NumberFormat(code, { style: 'unit', unit, unitDisplay: 'short' }).format(n)
    assert.equal(app.playtimeLabel(60), 'Total playtime: ' + fmt(1, 'minute'))
    assert.equal(app.playtimeLabel(3600), 'Total playtime: ' + fmt(1, 'hour'))
    assert.equal(app.playtimeLabel(52379), `Total playtime: ${fmt(14, 'hour')} ${fmt(32, 'minute')}`)
    if (code === 'en') continue
    const catalog = (await import('../src/locales/' + code + '.ts')).default
    for (const key of ['Total playtime: {0}', 'Total playtime', 'Reset total playtime?', 'Could not reset playtime.',
      'Counts time in games started here, including menus and pauses.',
      'This clears the local counter for all profiles. Saves are unaffected.']) {
      assert.ok(catalog[key] && catalog[key] !== key, code + ' ' + key)
      assert.doesNotMatch(catalog[key], /\?\?|\uFFFD/)
      assert.deepEqual(catalog[key].match(/\{\d\}/g), key.match(/\{\d\}/g))
    }
  }
})

test('a delayed read cannot overwrite a newer checkpoint and unavailable totals are hidden', async () => {
  const app = fixture()
  const pending = Promise.withResolvers()
  app.invoke = () => pending.promise
  const older = app.refreshPlaytime()
  app.invoke = async () => 120
  await app.refreshPlaytime()
  pending.resolve(0)
  await older
  assert.equal(app.label.textContent, app.playtimeLabel(120))
  assert.equal(app.label.hidden, false)
  app.invoke = async () => null
  await app.refreshPlaytime()
  assert.equal(app.label.hidden, true)
})

test('reset requires confirmation and an idle launcher, and never writes config', async () => {
  const app = fixture()
  app.confirmAction = async () => false
  await app.resetPlaytime()
  app.confirmAction = async () => { app.process = { active: true }; return true }
  await app.resetPlaytime()
  app.process = null
  app.benchmarkActive = true
  app.confirmAction = async () => true
  await app.resetPlaytime()
  assert.deepEqual(app.calls, [])
  app.benchmarkActive = false
  await app.resetPlaytime()
  assert.deepEqual(app.calls, ['reset_playtime'])
  assert.equal(app.flash, 'Saved')
  app.invoke = async () => { throw new Error('unsupported version') }
  await app.resetPlaytime()
  assert.equal(app.error, 'Could not reset playtime.')
})
