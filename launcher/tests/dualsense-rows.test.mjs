import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { registerHooks } from 'node:module'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import ts from 'typescript'
import { hdrSliderFields } from '../src/controls.ts'
import { setLanguage, t } from '../src/i18n.ts'
import { launcherScript, statements } from './launcher-source.mjs'

// Resolve the extensionless imports that Vite normally handles.
registerHooks({
  resolve(specifier, context, next) {
    return next(specifier.startsWith('.') && !specifier.endsWith('.ts') ? specifier + '.ts' : specifier, context)
  },
})
globalThis.document ??= { documentElement: {} }
const { groups } = await import('../src/pages/settings/sections.ts')
const read = path => readFileSync(new URL('../' + path, import.meta.url), 'utf8').replaceAll('\r\n', '\n')
const languages = readdirSync(new URL('../src/locales/', import.meta.url)).filter(name => name.endsWith('.ts')).map(name => name.slice(0, -3))
const esc = text => String(text).replaceAll('&', '&amp;').replaceAll('"', '&quot;').replaceAll('<', '&lt;')

// What the launcher gets from settings.rs for the keys these tests draw.
const strengths = ['1', '2', '3', '4', '5', '6', '7', '8', '9', '10']
const connection = { key: 'controller_connection', label: 'Controller connection', defaultDetail: 'auto', choices: ['auto', 'bluetooth', 'usb'] }
const definitions = [
  connection,
  { key: 'controller_vibration_strength', label: 'Vibration strength', defaultDetail: '10', choices: ['off', ...strengths] },
  { key: 'controller_haptics_boost', label: 'Haptics boost', defaultDetail: 'off', choices: ['off', 'low', 'medium', 'high', 'max'] },
  { key: 'controller_trigger_strength', label: 'Trigger strength', defaultDetail: '10', choices: strengths },
  { key: 'controller_trigger_aim', label: 'Aim trigger', defaultDetail: 'match trigger strength', choices: ['off', ...strengths] },
  { key: 'shadow_resolution', label: 'Shadow resolution', defaultDetail: '2048', choices: ['1024'] },
]

function fixture(values = {}) {
  const names = ['renderTitleSettingRow', 'formatChoiceLabel', 'isAutoDefault', 'defaultChoiceLabel', 'displayChoice', 'isTitleModified', 'settingValue']
  const nodes = statements.filter(node => ts.isFunctionDeclaration(node) && names.includes(node.name?.text) ||
    ts.isVariableStatement(node) && node.declarationList.declarations[0].name.getText() === 'TITLE_CASE')
  const state = {
    config: { launch: {} }, values, pendingSettingWrites: {}, definitions: new Map(definitions.map(def => [def.key, def])),
    isNvidiaGpu: () => true, isBinarySwitchDef: () => false, percentageKeys: new Set(), getFieldDimState: () => ({ disabled: false }),
    titleSwitchOff: {}, segmentedTitleControls: {}, friendlyDescriptions: {}, hdrSliderFields, icons: {},
    t, esc, tx: (...args) => esc(t(...args)),
  }
  runInNewContext(launcherScript(nodes.map(node => node.getText().replace(/^export /, '')).join('\n')), state)
  return key => {
    const row = state.renderTitleSettingRow(state.definitions.get(key))
    return {
      options: [...row.matchAll(/<option value="([^"]*)"( selected)?>([^<]*)</g)].map(([, value, selected, text]) => ({ value, text, selected: !!selected })),
      modified: row.includes('is-modified'),
    }
  }
}

test('DualSense rows say Default (...), the others Auto (...), in every language', async () => {
  const first = key => fixture()(key).options[0]
  const expected = { controller_vibration_strength: 'Default (10)', controller_haptics_boost: 'Default (Off)', controller_trigger_strength: 'Default (10)', controller_trigger_aim: 'Match trigger strength', shadow_resolution: 'Auto (2048)' }
  await setLanguage('en', null)
  // Only the text: what is saved is the default as before.
  for (const [key, text] of Object.entries(expected)) assert.deepEqual(first(key), { value: 'default', text, selected: true })
  for (const code of languages) {
    await setLanguage(code, null)
    assert.equal(first('controller_vibration_strength').text, esc(t('Default ({0})', '10')), code)
    assert.notEqual(t('Default ({0})', '10'), 'Default (10)', code)
    assert.notEqual(t('Haptics boost'), 'Haptics boost', code)
    assert.deepEqual(fixture()('controller_haptics_boost').options.map(o => o.text).slice(1), ['Off', 'Low', 'Medium', 'High', 'Max'].map(w => esc(t(w))), code)
    assert.equal(first('shadow_resolution').text, esc(t('Auto ({0})', '2048')), code)
    assert.notEqual(t('Match trigger strength'), 'Match trigger strength', code)
  }
  await setLanguage('en', null)
})

test('where Auto is a real choice it says Auto and is in the list once', async () => {
  await setLanguage('en', null)
  const list = [['default', 'Auto'], ['bluetooth', 'Bluetooth'], ['usb', 'USB']]
  for (const [value, selected, modified] of [[undefined, 'default', false], ['auto', 'default', false], ['usb', 'usb', true]]) {
    // F10 can have saved auto itself.
    const row = fixture(value ? { controller_connection: value } : {})('controller_connection')
    assert.deepEqual(row.options.map(({ value, text }) => [value, text]), list)
    assert.equal(row.options.find(option => option.selected).value, selected)
    assert.equal(row.modified, modified, String(value))
  }
})

test('each F10 DualSense option sits once in Controls, before the launch-time Controller group', () => {
  // The buttons' rows (what each presses, the Edge's back buttons) are the Controller page's.
  const keys = [...read('../crates/larp-game/src/settings.rs').matchAll(/key: "(controller_\w+)"/g)].map(m => m[1])
    .filter(key => !key.startsWith('controller_remap_') && !key.startsWith('controller_edge_'))
  assert.ok(keys.length > 0)
  const controls = groups.controls
  const before = controls.slice(0, controls.findIndex(([label]) => label === 'Controller')).flatMap(([, keys]) => keys)
  for (const key of keys) assert.equal(before.filter(k => k === key).length, 1, key)
  assert.equal(controls.at(-1)[0], 'Controller')
})
