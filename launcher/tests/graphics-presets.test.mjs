import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import ts from 'typescript'
import { launcherScript, modules, statements, withDlss } from './launcher-source.mjs'
import { defaultUpscalerMode, launchFields, outputSize, segmentedTitleControls } from '../src/controls.ts'

const source = modules.find(m => m.fileName === 'graphics-presets.ts')
const names = ['runtimeInstallStatus', 'runtimePercent', 'drawRuntimeProgress', 'frameGenProvider', 'warnNeuralRendering', 'launchHook', 'selectedLaunchHook', 'unlockerRelevant', 'selectedFrameGenProvider', 'neuralRenderingWarning', 'settingValue', 'dlssFgStackState', 'renderPresetRow', 'graphicsSummary',
  'presetControls', 'verdict', 'renderGraphicsTop', 'showPreset', 'focusRow', 'runAction',
  'applySetupFix', 'recommendedPreset', 'frameGenerationOptions', 'frameGeneratorNotes', 'selectedRuntimes', 'runtimePlan', 'builtInDlss', 'vendor', 'isTitleModified',
  'renderConsoleProfileControl', 'renderChoices', 'renderSegmentedHtml', 'renderLaunchFieldRow', 'fields',
  'displayChoice', 'isAutoDefault', 'defaultChoiceLabel', 'renderPlayProfiles', 'renderDlssRuntimeCallouts', 'defaultResolutionLabel', 'formatChoiceLabel']
const nodes = [
  ...source.statements.filter(node => !ts.isImportDeclaration(node)),
  ...statements.filter(node => ts.isFunctionDeclaration(node) && names.includes(node.name?.text) ||
    ts.isVariableStatement(node) && ['TITLE_CASE', 'customHint'].includes(node.declarationList.declarations[0].name.getText())),
]
const script = launcherScript(nodes.map(node => node.getText().replace(/^export /, '')).join('\n'))
const title = readFileSync(new URL('../../crates/larp-game/src/settings.rs', import.meta.url), 'utf8')
const advanced = [...title.matchAll(/untested\("([^"]+)".*/g)]
const t = (text, ...args) => text.replace(/\{(\d+)\}/g, (_, i) => args[i])

function fixture(arch = 'ampere') {
  const app = {
    config: { activeProfile: 'Default', profiles: {}, launch: { console: 'series-s', resolution: 'default',
      useMfgUnlocker: false, dlssInt8: 'off' }, paths: { dataDir: 'data', larpExe: 'test' } },
    settingsLoaded: true, hardwarePending: false, hardware: { arch, vramBytes: 12 * 2 ** 30, displayWidth: 1920, displayHeight: 1080 },
    definitions: new Map(advanced.map(([, key]) => [key, { key, advanced: true }])),
    values: { frame_rate: '40', motion_blur: 'on', depth_of_field: 'off', hdr: 'on', gamma: '10', panel_scale: '75%' },
    hdrSliderFields: [], writes: [], pendingSettingWrites: {}, packages: [], runtimesChecked: true,
    t, tx: t, listSeparator: () => ', ', esc: String, icons: {}, launchFields, consoleField: launchFields.find(f => f.key === 'console'),
    isLaunchModified: () => false, defaultUpscalerMode, outputSize, segmentedTitleControls,
    isNvidiaGpu: () => arch !== 'rdna3', isBusyProcess: () => false, getFieldDimState: () => ({ disabled: false }),
    clearTrimUndo() {}, compactGpuName: String, renderFitHint: () => '', renderResolutionSelectHtml: () => app.defaultResolutionLabel(),
    renderProfileSelect: () => '<select>',
    forkDefaultProfile() { app.config.activeProfile = 'Mine' },
    refreshSettingsViewPreservingFocus() {}, saveConfig: async () => {},
    flushSettingWrites() { app.writes.push(app.pendingSettingWrites); app.pendingSettingWrites = {} },
  }
  runInNewContext(script, withDlss(app))
  return app
}

function presetButton(html, id) {
  const button = [...html.matchAll(/<button\b[^>]*>/g)].map(match => match[0])
    .find(tag => tag.includes('id="graphics-' + id + '"'))
  assert.ok(button, 'missing preset button: ' + id)
  assert.match(button, /role="radio"/)
  assert.match(button, /data-action="graphics-preset"/)
  assert.ok(button.includes('data-profile="' + id + '"'))
  return button
}

function assertCustom(html, active, enabled) {
  const button = presetButton(html, 'custom')
  assert.equal(button.includes('aria-checked="true"'), active)
  assert.equal(button.includes('disabled'), !enabled)
  assert.equal(button.includes('title="Restore custom settings"'), enabled)
}

// Use the rendered action and profile to exercise the same dispatcher as a button click.
async function clickPreset(app, id, html = app.renderGraphicsTop({})) {
  const button = presetButton(html, id)
  assert.doesNotMatch(button, /disabled/)
  await app.runAction(button.match(/data-action="([^"]+)"/)[1], {
    dataset: { profile: button.match(/data-profile="([^"]+)"/)[1] },
  })
}

test('the labeled graphics buttons and search results save and restore Custom for every quality tier', async () => {
  for (const id of ['max-fps', 'performance', 'balanced', 'quality']) {
    const app = fixture()
    app.values.draw_scale = '92%'
    const before = { ...app.values }
    const html = app.renderGraphicsTop({ budget_gb: 12, reasons: [] })
    assert.match(html, />Quality preset<\/div>\s*<div class="looks" role="radiogroup" aria-label="Quality preset">/)
    assert.deepEqual([...html.matchAll(/data-art="([^"]+)"/g)].map(m => m[1]), ['max-fps', 'performance', 'balanced', 'quality'])
    assert.equal(html.match(/tabindex="0"/g).length, 1)
    assertCustom(html, true, false)
    await clickPreset(app, id, html)
    assert.equal(app.customPreset().settings.draw_scale, '92%')
    for (const row of [app.renderGraphicsTop({}), app.renderPresetRow()]) {
      assert.match(presetButton(row, id), /aria-checked="true"\s+tabindex="0"/)
      assertCustom(row, false, true)
      assert.match(row, /data-action="undo-preset"/)
    }
    await clickPreset(app, 'custom', app.renderPresetRow())
    assert.deepEqual(app.values, before)
    assertCustom(app.renderGraphicsTop({}), true, false)
    await app.runAction('undo-preset')
    assert.equal(app.graphicsPresets().find(app.matchesPreset).id, id)
    assert.doesNotMatch(app.renderGraphicsTop({}), /undo-preset/)
    assertCustom(app.renderGraphicsTop({}), false, true)
  }
})

test('hovering Custom previews the saved mix without applying it', async () => {
  const app = fixture()
  app.values.draw_scale = '92%'
  await clickPreset(app, 'balanced')
  const info = { dataset: {} }
  app.el = () => info
  app.document = { querySelector: () => null, querySelectorAll: () => [] }
  app.settingCopy = Object.fromEntries(['upscaler_mode', 'texture_detail', 'draw_scale', 'crowd_density', 'traffic_density']
    .map(label => [label, { label }]))
  app.formatSliderReadout = (_, text) => ({ text })
  app.focusRow({ target: { closest: selector => selector === '.look' ? { dataset: { profile: 'custom' } } : null } })
  assert.match(info.innerHTML, /Restore custom settings.*92%/s)
  assert.equal(app.writes.length, 1)
  assert.equal(app.values.draw_scale, '80%')
})

test('all four graphics tiers preserve the console profile and personal choices on both vendors', () => {
  for (const arch of ['blackwell', 'rdna3']) {
    const app = fixture(arch)
    app.packages = [{ id: 'streamline', status: 'Verified' }]
    const personal = { ...app.values }
    const nvidia = arch === 'blackwell'
    app.applyConsoleProfile('ps5-pro')
    assert.equal(app.activeConsoleProfile(), 'ps5-pro')
    assert.equal(app.config.launch.console, 'series-x')
    assert.match(app.graphicsSummary(), /^PS5 Pro/)
    const pro = app.writes[0]
    assert.equal(pro.tree_tessellation_enabled, 'off')
    assert.equal(pro.bvh_quality, 'ultra')
    assert.equal(pro.ray_reconstruction, nvidia ? 'on' : 'default')
    assert.equal(pro.reflex, nvidia ? 'boost' : 'default')
    assert.equal(app.experimentalOverrides().length, 0)
    for (const [key, value] of Object.entries(pro)) {
      const line = advanced.find(([, name]) => key === name)?.[0]
      if (!line) {
        assert.ok(title.includes('key: "' + key + '"'), key)
        continue
      }
      if (value === 'default') continue
      const table = line.match(/, (QUALITY|SWITCH), When::/)?.[1]
      const choices = table ? title.split('const ' + table + ':')[1].split('];')[0] : line
      assert.ok(choices.includes('c("' + value + '",'), key + '=' + value)
    }
    for (const key of ['desired_fps', 'graphics_quality_preset', 'first_person', 'resolution', ...Object.keys(personal)]) {
      assert.ok(!(key in pro), key)
    }
    assert.equal(app.graphicsPresets().length, 4)
    for (const [id, mode, draw, density] of [
      ['max-fps', 'performance', '50%', '40%'], ['performance', 'balanced', '70%', '50%'],
      ['balanced', 'quality', '80%', '75%'], ['quality', 'quality', '100%', '100%'],
    ]) {
      app.values.lod_scale = '0.25'
      app.applyGraphicsPreset(id)
      const batch = app.writes.at(-1)
      assert.deepEqual(Object.keys(batch).sort(), Object.keys(app.writes[1]).sort())
      for (const key of Object.keys(pro)) {
        assert.ok(!(key in batch), key)
        assert.equal(app.settingValue(key), pro[key])
      }
      assert.equal(batch.draw_scale, draw)
      assert.equal(batch.lod_scale, 'default')
      assert.equal(batch.crowd_density, density)
      assert.equal(batch.traffic_density, density)
      assert.equal(batch.texture_detail, id === 'max-fps' ? '1 level down' : 'full')
      assert.equal(batch.upscaler_mode, mode)
      assert.equal(batch.upscaler, nvidia ? 'dlss' : 'fsr')
      assert.equal(batch.frame_generator, batch.upscaler)
      assert.equal(batch.frame_generation, '2x')
      assert.equal(app.activeConsoleProfile(), 'ps5-pro')
      assert.equal(app.config.launch.resolution, 'default')
      for (const [key, value] of Object.entries(personal)) assert.equal(app.values[key], value)
      assert.equal(app.graphicsPresets().find(app.matchesPreset).id, id)
    }
    assert.equal(app.writes.length, 5)
    for (const id of ['series-x', 'series-s']) {
      assert.equal(app.activeConsoleProfile(), 'ps5-pro')
      app.applyConsoleProfile(id)
      const reset = app.writes.at(-1)
      assert.deepEqual(Object.keys(reset).sort(), Object.keys(pro).sort())
      for (const [key, value] of Object.entries(reset)) {
        assert.equal(value, key === 'reflex' && nvidia ? 'on' : 'default', key)
      }
      assert.equal(app.activeConsoleProfile(), id)
      assert.equal(app.graphicsPresets().find(app.matchesPreset).id, 'quality')
      app.undoGraphicsPreset()
      assert.equal(app.activeConsoleProfile(), 'ps5-pro')
    }
  }
})

test('Series S and X switches and Undo only change the console, preserving custom detail, RR and Reflex', () => {
  const app = fixture()
  Object.assign(app.values, {
    bvh_quality: 'high', tree_tessellation_enabled: 'on', ray_reconstruction: 'on', reflex: 'boost',
  })
  const values = { ...app.values }
  const launch = { ...app.config.launch }
  for (const console of ['series-x', 'series-s']) {
    app.applyConsoleProfile(console)
    assert.deepEqual(app.config.launch, { ...launch, console })
    assert.deepEqual(app.values, values)
  }
  app.values.reflex = 'off'
  app.undoGraphicsPreset()
  assert.equal(app.activeConsoleProfile(), 'series-x')
  assert.deepEqual(app.values, { ...values, reflex: 'off' })
  assert.equal(app.writes.length, 0)
})

test('downgrading customized Pro removes each unchanged override and preserves personal choices', () => {
  for (const id of ['series-x', 'series-s']) {
    const app = fixture()
    app.tab = 'Settings'
    app.applyConsoleProfile('ps5-pro')
    const pro = app.writes[0]
    const custom = { bvh_quality: 'high', reflex: 'off', ray_reconstruction: 'off' }
    Object.assign(app.values, custom)
    assert.equal(app.activeConsoleProfile(), 'ps5-pro')
    app.applyConsoleProfile(id)
    assert.equal(app.activeConsoleProfile(), id)
    for (const key of Object.keys(pro)) {
      assert.equal(app.settingValue(key), custom[key] ?? 'default', key)
      assert.equal(key in app.writes.at(-1), !(key in custom), key)
    }
    assert.doesNotMatch(app.fields(['console', 'preset']), /undo-preset/)
  }
})

test('leaving Pro from the console row gives back the values chosen before Pro and keeps edits made under Pro', () => {
  for (const id of ['series-x', 'series-s']) {
    const app = fixture('blackwell')
    app.tab = 'Settings'
    app.config.launch.console = 'series-x'
    const before = { ray_reconstruction: 'on', reflex: 'on', texture_streaming_quality: 'medium', bvh_quality: 'high' }
    Object.assign(app.values, before)
    app.applyConsoleProfile('ps5-pro')
    assert.equal(app.activeConsoleProfile(), 'ps5-pro')
    assert.equal(app.settingValue('texture_streaming_quality'), 'high')
    app.values.water_quality = 'low'
    app.applyConsoleProfile(id)
    assert.equal(app.activeConsoleProfile(), id)
    for (const [key, value] of Object.entries(before)) assert.equal(app.settingValue(key), value, key)
    assert.equal(app.settingValue('water_quality'), 'low')
    assert.equal(app.settingValue('tree_tessellation_enabled'), 'default')
    assert.ok(!('water_quality' in app.writes.at(-1)))
    app.undoGraphicsPreset()
    assert.equal(app.activeConsoleProfile(), 'ps5-pro')
    app.applyConsoleProfile(id)
    // Given back once: a later way back to Pro does not reuse them.
    assert.equal(app.settingValue('texture_streaming_quality'), 'default')
  }
})

test('leaving Pro ignores the values saved before Pro in another profile or data folder', () => {
  for (const change of [app => { app.config.activeProfile = 'Other' }, app => { app.config.paths.dataDir = 'other' }]) {
    const app = fixture('blackwell')
    app.tab = 'Settings'
    app.config.launch.console = 'series-x'
    Object.assign(app.values, { ray_reconstruction: 'on', texture_streaming_quality: 'medium' })
    app.applyConsoleProfile('ps5-pro')
    change(app)
    app.applyConsoleProfile('series-x')
    assert.equal(app.activeConsoleProfile(), 'series-x')
    assert.equal(app.settingValue('ray_reconstruction'), 'default')
    assert.equal(app.settingValue('texture_streaming_quality'), 'default')
  }
})

test('previous 0.9.0 Pro profiles keep generation-specific ownership on downgrade and overrides', () => {
  const legacyValues = {
    reflection_quality: 'high',
    volumetrics_quality: 'medium',
    texture_streaming_quality: 'medium',
    ped_max_texture_quality: 'high',
    ped_prop_max_texture_quality: 'high',
    weapon_max_texture_quality: 'medium',
    vrs_enabled: 'on',
  }
  for (const id of ['series-x', 'series-s']) {
    const app = fixture('blackwell')
    app.tab = 'Settings'
    app.applyConsoleProfile('ps5-pro')
    // Simulate a saved 0.9.0 Pro profile reloaded on a fresh launcher session
    // where the user had manually upgraded reflection_quality and full_reflections.
    const savedValues = { ...app.values, ...legacyValues, reflection_quality: 'ultra', full_reflections: 'on', water_quality: 'low' }
    const fresh = fixture('blackwell')
    fresh.tab = 'Settings'
    fresh.config.launch.console = 'series-x'
    Object.assign(fresh.values, savedValues)
    assert.equal(fresh.activeConsoleProfile(), 'ps5-pro')
    assert.deepEqual(Array.from(fresh.experimentalOverrides()).sort(), ['reflection_quality', 'water_quality'])
    fresh.applyConsoleProfile(id)
    assert.equal(fresh.activeConsoleProfile(), id)
    for (const key of Object.keys(legacyValues)) {
      const expected = key === 'reflection_quality' ? 'ultra' : 'default'
      assert.equal(fresh.settingValue(key), expected, key)
    }
    assert.equal(fresh.settingValue('bvh_quality'), 'default')
    assert.equal(fresh.settingValue('full_reflections'), 'on')
    assert.equal(fresh.settingValue('water_quality'), 'low')
    assert.deepEqual(Array.from(fresh.experimentalOverrides()).sort(), ['reflection_quality', 'water_quality'])
  }

  // Current 0.9.1 Pro keeps its generation when the user tweaks four of the seven
  // changed settings back to old values, both with beforePro tracked and after reload.
  const fourTweaks = {
    reflection_quality: 'high',
    volumetrics_quality: 'medium',
    texture_streaming_quality: 'medium',
    vrs_enabled: 'on',
  }
  const tracked = fixture('blackwell')
  tracked.tab = 'Settings'
  tracked.config.launch.console = 'series-x'
  Object.assign(tracked.values, { reflection_quality: 'low', vrs_enabled: 'off' })
  tracked.applyConsoleProfile('ps5-pro')
  Object.assign(tracked.values, fourTweaks)
  assert.equal(tracked.activeConsoleProfile(), 'ps5-pro')
  assert.deepEqual(Array.from(tracked.experimentalOverrides()).sort(), Object.keys(fourTweaks).sort())
  const reloadedValues = { ...tracked.values }
  tracked.applyConsoleProfile('series-x')
  for (const [key, value] of Object.entries(fourTweaks)) {
    assert.equal(tracked.settingValue(key), value, key)
  }
  assert.equal(tracked.settingValue('full_reflections'), 'default')
  assert.equal(tracked.settingValue('bvh_quality'), 'default')

  // Even after a restart (no beforePro), four tweaks still stay current-generation.
  const reloaded = fixture('blackwell')
  reloaded.tab = 'Settings'
  reloaded.config.launch.console = 'series-x'
  Object.assign(reloaded.values, reloadedValues)
  assert.equal(reloaded.activeConsoleProfile(), 'ps5-pro')
  assert.deepEqual(Array.from(reloaded.experimentalOverrides()).sort(), Object.keys(fourTweaks).sort())
  reloaded.applyConsoleProfile('series-x')
  for (const [key, value] of Object.entries(fourTweaks)) {
    assert.equal(reloaded.settingValue(key), value, key)
  }
  assert.equal(reloaded.settingValue('full_reflections'), 'default')
  assert.equal(reloaded.settingValue('bvh_quality'), 'default')
})

test('Radeon treats imported DLSS generation as Auto, limits it to 2× and keeps the saved preference for Undo', () => {
  const app = fixture('rdna3')
  app.hardware.vendorId = 0x1002
  app.packages = ['fsr', 'streamline', 'mfg'].map(id => ({ id, status: 'Missing' }))
  Object.assign(app.values, { frame_generator: 'dlss', frame_generation: '4x', upscaler: 'off' })
  assert.equal(app.settingValue('frame_generator'), 'default')
  assert.equal(app.isTitleModified('frame_generator'), true)
  const options = app.frameGenerationOptions()
  assert.deepEqual(options.filter(o => o.disabled).map(o => o.value), ['3x', '4x', '5x', '6x'])
  const render = (key, choices) => app.renderSegmentedHtml('setting', key, app.settingValue(key), choices)
  assert.match(render('frame_generation', options), /data-seg-value="2x"\s+aria-checked="true"/)
  assert.match(render('frame_generator', segmentedTitleControls.frame_generator), /data-seg-value="default"\s+aria-checked="true"/)
  assert.deepEqual(Array.from(app.selectedRuntimes().recommended, pkg => pkg.id), ['fsr'])
  assert.match(app.frameGeneratorNotes('frame_generator').info[0], /FSR Frame Generation supports 2× only/)
  assert.equal(app.selectedFrameGenProvider(), 'none')
  app.applyGraphicsPreset('balanced')
  app.undoGraphicsPreset()
  assert.equal(app.values.frame_generator, 'dlss')
  assert.equal(app.values.frame_generation, '4x')
})

test('Recommended settings clear Pro when switching to Series S and preserve ordinary Series X tweaks', async () => {
  for (const pro of [true, false]) {
    const app = fixture()
    app.tab = 'System'
    app.setupResults = {}
    app.renderPane = () => {}
    let cleared = false
    app.clearTrimUndo = () => { cleared = true }
    app.applyConsoleProfile(pro ? 'ps5-pro' : 'series-x')
    if (!pro) Object.assign(app.values, { bvh_quality: 'high', ray_reconstruction: 'on', reflex: 'boost' })
    app.hardware.vramBytes = 8 * 2 ** 30
    assert.equal(await app.applySetupFix('preset'), true)
    assert.equal(cleared, true)
    assert.equal(app.activeConsoleProfile(), 'series-s')
    assert.equal(app.settingValue('bvh_quality'), pro ? 'default' : 'high')
    assert.equal(app.settingValue('ray_reconstruction'), pro ? 'default' : 'on')
    assert.equal(app.settingValue('reflex'), pro ? 'on' : 'boost')
    assert.equal(app.writes.length, pro ? 2 : 0)
    if (pro) assert.deepEqual(Object.keys(app.writes[1]).sort(), Object.keys(app.writes[0]).sort())
  }
})

test('smart 2x requires verified runtimes for older RTX, respects Linux pins and never unlocks Blackwell or AMD', () => {
  for (const arch of ['turing', 'ampere', 'ada', 'blackwell', 'rdna3']) {
    const app = fixture(arch)
    for (const status of ['Missing', 'Verified']) {
      app.packages = [{ id: 'streamline', status: 'Verified' }, { id: 'mfg', status }]
      const fg = app.smartFrameGeneration()
      const unlock = status === 'Verified' && ['turing', 'ampere'].includes(arch)
      assert.equal(fg.launch.useMfgUnlocker, unlock)
      assert.equal(fg.settings.frame_generator, unlock || ['ada', 'blackwell'].includes(arch) ? 'dlss' : 'fsr')
    }
    const off = app.smartFrameGeneration(false)
    assert.ok(!('useMfgUnlocker' in off.launch), 'turning frame generation off preserves the unlocker preference')
    assert.equal(off.settings.frame_generation, 'default')
    app.config.linux = { pins: { upscaler: 'fsr', upscaler_mode: 'balanced', frame_generation: 'off' } }
    app.applyGraphicsPreset('quality')
    for (const key of Object.keys(app.config.linux.pins)) assert.ok(!(key in app.writes[0]))
    assert.equal(app.config.launch.useMfgUnlocker, false)
    assert.equal(app.graphicsPresets().find(app.matchesPreset).id, 'quality')
    assert.match(app.graphicsSummary(), /FSR Balanced.*1920×1080/)
  }
})

test('smart presets use Streamline and preserve neural rendering when choosing 2x', () => {
  for (const arch of ['turing', 'ampere', 'ada', 'blackwell', 'rdna3', 'unknown']) {
    const app = fixture(arch)
    app.values.neural_rendering = 'on'
    app.config.launch.useMfgUnlocker = true
    app.packages = [{ id: 'mfg', status: 'Verified' }]
    for (const mode of ['off', 'm-int8', 'auto-performance']) {
      app.config.launch.dlssInt8 = mode
      app.packages = app.packages.filter(pkg => pkg.id !== 'streamline')
      assert.equal(app.smartFrameGeneration().settings.frame_generator, 'fsr')
      app.packages.push({ id: 'streamline', status: 'Verified' })
      const native = ['ada', 'blackwell'].includes(arch)
      const int8 = ['turing', 'ampere'].includes(arch) && mode !== 'off'
      const fg = app.smartFrameGeneration()
      assert.equal(fg.settings.frame_generator, native || int8 ? 'dlss' : 'fsr', arch + mode)
      assert.equal(fg.settings.frame_generation, '2x')
      assert.equal(fg.launch.useMfgUnlocker, false)
      app.applyGraphicsPreset('balanced')
      assert.equal(app.config.launch.useMfgUnlocker, false)
      assert.equal(app.values.neural_rendering, 'on')
      assert.doesNotMatch(app.neuralRenderingWarning(), /openNR/)
    }
  }
})

test('Play warns about a manual DLSS conflict before launch and clears it at native 2x', () => {
  const app = fixture('ada')
  Object.assign(app.values, { neural_rendering: 'on', frame_generation: '3x' })
  assert.match(app.neuralRenderingWarning(), /role="note".*openNR.*GPU hang/s)
  app.values.frame_generation = '2x'
  app.config.launch.useMfgUnlocker = true
  assert.doesNotMatch(app.neuralRenderingWarning(), /openNR/)
})

test('Graphics shows the active preset, gated Pro and a profile-scoped one-step Undo', () => {
  const app = fixture()
  const html = app.fields(['preset','console'])
  assert.match(html, /Quality preset.*Console profile/s)
  assert.doesNotMatch(html, /<select[^>]*id="graphics-preset"/)
  assertCustom(html, true, false)
  assert.match(app.defaultResolutionLabel(), /Auto \(1920×1080\)/)
  const { displayWidth, displayHeight } = app.hardware
  Object.assign(app.hardware, { displayWidth: 3840, displayHeight: 1600 })
  app.config.launch.ultrawide = true
  assert.match(app.defaultResolutionLabel(), /Auto \(3840×1600\)/)
  app.config.launch.ultrawide = false
  assert.doesNotMatch(app.defaultResolutionLabel(), /3840×1600/)
  Object.assign(app.hardware, { displayWidth, displayHeight })
  const choices = [...html.matchAll(/data-seg-key="console" data-seg-value="([^"]+)"/g)].map(m => m[1])
  assert.deepEqual(choices, ['series-s', 'series-x', 'ps5-pro'])
  assert.deepEqual(segmentedTitleControls.frame_generation.map(o => o.value), ['default', '2x', '3x', '4x', '5x', '6x'])
  assert.deepEqual(segmentedTitleControls.frame_rate.map(o => o.value), ['default', '20', '30', '40', '60', '120'])
  app.hardware.vramBytes = 11.49 * 2 ** 30
  assert.doesNotMatch(app.renderConsoleProfileControl(), /data-seg-value="ps5-pro"[^>]*disabled/)
  assert.doesNotMatch(app.renderConsoleProfileControl(), /quick-hint/)
  app.applyConsoleProfile('ps5-pro')
  assert.equal(app.activeConsoleProfile(), 'ps5-pro')
  assert.match(app.renderConsoleProfileControl(), /quick-hint reason">Needs 12 GB VRAM/)
  assert.match(app.fields(['console']), /quick-hint reason">Needs 12 GB VRAM/)
  app.hardware.vramBytes = 12 * 2 ** 30
  assert.doesNotMatch(app.renderConsoleProfileControl(), /Needs 12 GB VRAM/)
  app.hardware.vramBytes = 0
  assert.doesNotMatch(app.renderConsoleProfileControl(), /Needs 12 GB VRAM/)
  app.hardware.vramBytes = 8 * 2 ** 30
  assert.match(app.renderConsoleProfileControl(), /quick-hint reason">Needs 12 GB VRAM/)
  assert.equal(app.config.activeProfile, 'Mine')
  app.applyGraphicsPreset('performance')
  app.config.launch.resolution = '1280x720'
  Object.assign(app.values, { frame_rate: '60', hdr: 'off', motion_blur: 'off', depth_of_field: 'on', frame_generation: 'off' })
  assert.equal(app.graphicsPresets().find(app.matchesPreset).id, 'performance')
  app.values.draw_scale = '90%'
  assertCustom(app.renderPresetRow(), true, false)
  assert.match(app.renderPresetRow(), /undo-preset/)
  app.config.activeProfile = 'Other'
  app.undoGraphicsPreset()
  assert.equal(app.writes.length, 2)
  app.config.activeProfile = 'Mine'
  app.undoGraphicsPreset()
  app.undoGraphicsPreset()
  assert.equal(app.writes.length, 3)
  assert.equal(app.activeConsoleProfile(), 'ps5-pro')
  assert.equal(app.values.frame_rate, '60')
  assert.equal(app.config.launch.resolution, '1280x720')
  assert.doesNotMatch(app.renderPresetRow(), /undo-preset/)
})

test('console switch and Undo leave Quality, independent frame generation, and the 8 GB default intact', () => {
  const app = fixture()
  app.hardware.vramBytes = 8 * 2 ** 30
  app.applyGraphicsPreset('quality')
  assert.equal(app.activeConsoleProfile(), 'series-s')
  assert.equal(app.config.launch.console, 'series-s')
  app.hardware.vramBytes = 12 * 2 ** 30
  app.tab = 'Settings'
  app.applyConsoleProfile('ps5-pro')
  assert.match(app.fields(['console']), /data-seg-value="ps5-pro"\s+aria-checked="true".*undo-preset/s)
  app.values.frame_generation = 'off'
  app.undoGraphicsPreset()
  assert.equal(app.activeConsoleProfile(), 'series-s')
  assert.equal(app.settingValue('tree_tessellation_enabled'), 'default')
  assert.equal(app.values.frame_generation, 'off')
  assert.equal(app.graphicsPresets().find(app.matchesPreset).id, 'quality')
  app.applyConsoleProfile('ps5-pro')
  app.values.ray_reconstruction = 'off'
  assert.equal(app.activeConsoleProfile(), 'ps5-pro')
  app.values.tree_tessellation_enabled = 'on'
  assert.equal(app.activeConsoleProfile(), 'ps5-pro')
  app.values.upscaler = 'fsr'
  app.applyConsoleProfile('series-s')
  assert.equal(app.settingValue('tree_tessellation_enabled'), 'on')
  assert.equal(app.settingValue('ray_reconstruction'), 'off')
  assert.equal(app.settingValue('reflex'), 'default')
  app.applyConsoleProfile('ps5-pro')
  assert.match(app.fields(['console']), /undo-preset/)
  app.applyConsoleProfile('series-s')
  assert.equal(app.settingValue('reflex'), 'default')
  assert.doesNotMatch(app.fields(['console']), /undo-preset/)
  app.applyConsoleProfile('series-x')
  assert.doesNotMatch(app.fields(['console']), /undo-preset/)
})

test('INT8 install is offered once when DLSS uses it for both upscaling and frame generation', () => {
  const app = fixture('ampere')
  app.config.launch.dlssInt8 = 'auto-precision'
  app.packages = [{ id: 'dlss-int8', status: 'Missing' }]
  assert.match(app.renderDlssRuntimeCallouts(), /data-runtime="dlss-int8"/)
  app.values.frame_generation = '2x'
  assert.equal(app.renderDlssRuntimeCallouts(), '')
  assert.ok(app.dlssFgStackState().missingIds.includes('dlss-int8'))
  app.values.frame_generator = 'fsr'
  assert.match(app.renderDlssRuntimeCallouts(), /data-runtime="dlss-int8"/)
})

test('the Frame Warp install offer follows the active generator and upscaler', () => {
  const app = fixture()
  app.hardware.vendorId = 0x10de
  app.packages = [{ id: 'dlss-latewarp', status: 'Missing' }]
  Object.assign(app.values, { frame_warp: 'on', upscaler: 'dlss', frame_generation: '2x', frame_generator: 'fsr' })
  assert.equal(app.renderDlssRuntimeCallouts(), '')
  app.values.frame_generator = 'dlss'
  assert.match(app.renderDlssRuntimeCallouts(), /data-runtime="dlss-latewarp"/)
  app.values.upscaler = 'off'
  assert.equal(app.renderDlssRuntimeCallouts(), '')
})

test('experimental reset keeps curated Pro controls and targeted runtime installs track the GPU', () => {
  for (const arch of ['blackwell', 'ada']) {
    const app = fixture(arch)
    app.hardware.vendorId = 0x10de
    app.applyConsoleProfile('ps5-pro')
    app.values.lod_scale = '2'
    assert.equal(app.experimentalOverrides().length, 1)
    app.resetExperimental()
    assert.equal(app.activeConsoleProfile(), 'ps5-pro')
    app.values.neural_rendering = 'on'
    app.values.frame_warp = 'on'
    app.packages = ['dlss-nr', 'dlss-nr-compat', 'dlss-latewarp'].map(id => ({ id, status: 'Missing' }))
    const html = app.renderDlssRuntimeCallouts()
    assert.match(html, /Install Neural Rendering/)
    assert.doesNotMatch(html, /DLSS 5/)
    assert.ok(html.includes('data-runtime="' + (arch === 'blackwell' ? 'dlss-nr' : 'dlss-nr-compat') + '"'))
    assert.equal(html.match(/data-runtime=/g).length, 2)
    assert.match(html, /data-runtime="dlss-latewarp"/)
    for (const pkg of app.packages) pkg.status = 'Verified'
    assert.equal(app.renderDlssRuntimeCallouts(), '')
  }
})

test('Graphics distinguishes queued, installing and manual DLSS and updates only the progress text', () => {
  const s = fixture()
  s.tab = 'Settings'
  s.packages = [{ id: 'dlss', status: 'Missing' }]
  s.runtimeAuto = { manages: () => true, queuedIds: [] }
  assert.equal(s.renderDlssRuntimeCallouts(), '')
  s.runtimeAuto.queuedIds.push('dlss')
  s.runtimeProgress = { id: 'sdl', bytes: 4, total: 5 }
  assert.match(s.renderDlssRuntimeCallouts(), /Installing DLSS…/)
  assert.doesNotMatch(s.renderDlssRuntimeCallouts(), /button|80%/)
  s.runtimeProgress = { id: 'dlss', bytes: 52, total: 100 }
  assert.match(s.renderDlssRuntimeCallouts(), /data-runtime-percent="dlss">52%/)
  const slot = { dataset: { runtimePercent: 'dlss' } }
  s.document = { querySelectorAll: () => [slot] }
  s.runtimeProgress.bytes = 73
  s.drawRuntimeProgress()
  assert.equal(slot.textContent, '73%')
  s.runtimeProgress = undefined
  s.runtimeAuto = { manages: () => false, queuedIds: [] }
  assert.match(s.renderDlssRuntimeCallouts(), /data-runtime="dlss"/)
})

test('Custom survives multiple presets and restart, without forking Default twice or changing console details', async () => {
  const storage = new Map()
  const localStorage = { getItem: key => storage.get(key), setItem: (key, value) => storage.set(key, value) }
  const app = fixture()
  let forks = 0
  app.forkDefaultProfile = () => { forks++; app.config.activeProfile = 'Mine' }
  app.localStorage = localStorage
  app.config.launch.useMfgUnlocker = true
  Object.assign(app.values, { frame_generation: 'off', frame_generator: 'dlss', draw_scale: '92%', lod_scale: '0.25' })
  const before = { ...app.values }
  await clickPreset(app, 'quality')
  await clickPreset(app, 'performance')
  assert.equal(forks, 1)
  assert.equal(storage.size, 1)
  assert.match(presetButton(app.renderGraphicsTop({}), 'performance'), /aria-checked="true"/)
  assertCustom(app.renderGraphicsTop({}), false, true)
  const next = fixture()
  Object.assign(next, { config: structuredClone(app.config), values: { ...app.values }, localStorage })
  next.config.paths.dataDir = 'elsewhere'
  assertCustom(next.renderGraphicsTop({}), false, false)
  next.config.paths.dataDir = 'data'
  next.config.activeProfile = 'Other'
  next.applyGraphicsPreset('custom')
  assert.equal(next.writes.length, 0)
  next.config.activeProfile = 'Mine'
  next.values.bvh_quality = 'ultra'
  assertCustom(next.renderGraphicsTop({}), false, true)
  await clickPreset(next, 'custom')
  assert.deepEqual(next.values, { ...before, bvh_quality: 'ultra' })
  assert.equal(next.config.launch.useMfgUnlocker, true)
  assertCustom(next.renderGraphicsTop({}), true, false)
  await next.runAction('undo-preset')
  assert.equal(next.graphicsPresets().find(next.matchesPreset).id, 'performance')
})

test('a profile redraw stays usable after editing and a new custom mix replaces the old one', () => {
  const app = fixture()
  app.editingProfile = true
  assert.doesNotMatch(presetButton(app.renderPresetRow(), 'quality'), /disabled/)
  app.applyGraphicsPreset('quality')
  assert.equal(app.writes.length, 0)
  app.editingProfile = false
  app.applyGraphicsPreset('quality')
  app.values.draw_scale = '90%'
  app.applyGraphicsPreset('balanced')
  app.applyGraphicsPreset('custom')
  assert.equal(app.values.draw_scale, '90%')
  app.applyGraphicsPreset('performance')
  for (const pending of [{ hardwarePending: true }, { hardwarePending: false, settingsLoaded: false }]) {
    Object.assign(app, pending)
    const html = app.renderGraphicsTop({})
    assertCustom(html, false, false)
    assert.match(presetButton(html, 'quality'), /disabled/)
    assert.match(html, /data-action="undo-preset" disabled/)
  }
})

test('Custom respects new Linux pins and ignores unrelated keys from storage', () => {
  const app = fixture()
  app.values.draw_scale = '90%'
  app.applyGraphicsPreset('quality')
  const next = fixture()
  Object.assign(next, { config: app.config, values: app.values })
  const saved = app.customPreset()
  saved.launch.console = 'series-x'
  saved.settings.reflex = 'boost'
  next.config.linux = { pins: { upscaler: 'fsr', frame_generation: 'off' } }
  next.localStorage = { getItem: () => '{' }
  assertCustom(next.renderPresetRow(), false, false)
  next.localStorage.getItem = () => JSON.stringify(saved)
  next.applyGraphicsPreset('custom')
  assert.equal(next.writes[0].draw_scale, '90%')
  for (const key of ['upscaler', 'frame_generation', 'reflex']) assert.ok(!(key in next.writes[0]))
  assert.equal(next.config.launch.console, 'series-s')
})
