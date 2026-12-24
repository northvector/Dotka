import assert from 'node:assert/strict'
import { registerHooks } from 'node:module'
import test from 'node:test'
import { LAUNCHER_LANGUAGES, setLanguage, t } from '../src/i18n.ts'
import { frameGenProvider, launchHook, providers, runtimePlan, vendor, warnNeuralRendering } from '../src/runtimePlan.ts'

registerHooks({
  resolve(specifier, context, next) {
    return next(/^(\.\/locales\/|\.\/(controls|ui|i18n)$)/.test(specifier) ? specifier + '.ts' : specifier, context)
  },
})
const { renderMods } = await import('../src/mods.ts')

function fixture() {
  return {
    folders: [{ path: 'mods', default: true }, { path: 'other', fromEnv: true }],
    mods: [
      { name: '<x>&.asi', enabled: true, path: 'mods/<x>&.asi', folder: 'mods', shadowed: true },
      { name: 'a.dll', enabled: true, path: 'other/a.dll', folder: 'other', conflict: true },
    ],
    warnings: ['<script>bad()</script>'],
    noMods: true,
    vise: { enabled: true, canToggle: false, pluginsDir: 'plugins', scriptsDir: 'scripts', watch: false,
      plugins: [{ name: 'vise-luau.asi', enabled: false }], scripts: [{ name: 'one.luau', enabled: true }] },
  }
}
const inputs = html => html.match(/<input[^>]*>/g) ?? []

test('GitHub actions are separate from switches and only available on managed files', () => {
  const list = fixture()
  const path = list.mods[0].path
  const source = { repo: 'addons/test', version: '1.0' }
  const options = result => ({ checks: new Map([[path, { source, result }]]) })
  const update = options({ available: true, source, tag: '<v2>' })
  list.updates = { [path]: source }
  list.mods[0].shadowed = false
  const html = renderMods(list, '', false, false, update)
  assert.doesNotMatch(html, /data-action="mods-(install|update)"/)
  assert.match(html, /data-action="mods-check"/)
  assert.match(html, /addons\/test · 1.0/)
  assert.match(html, /Update available: &lt;v2&gt;/)
  assert.doesNotMatch(html, /<v2>/)
  assert.equal(html.match(/data-action="mods-link"/g).length, 1)
  assert.match(html, /data-path="mods\/&lt;x&gt;&amp;\.asi"/)
  for (const label of html.match(/<label\b.*?<\/label>/gs)) assert.doesNotMatch(label, /data-action="mods-/)
  const busy = renderMods(list, '', false, true, { ...update, progress: 'Checking…' })
  assert.match(busy, /role="status">Checking…/)
  for (const action of ['check', 'link']) {
    assert.match(busy, new RegExp('data-action="mods-' + action + '"[^>]*disabled'))
  }
  const failed = renderMods(list, '', false, false, options('<error>'))
  assert.match(failed, /Check failed · &lt;error&gt;/)
  assert.doesNotMatch(failed, /data-action="mods-update"/)
  const current = renderMods(list, '', false, false, options({ available: false }))
  assert.match(current, /Up to date/)
  assert.doesNotMatch(current, /data-action="mods-update"/)
  const unknown = renderMods(list, '', false, false, options({ available: null, tag: 'v2.0' }))
  assert.match(unknown, /Latest release: v2.0/)
  assert.doesNotMatch(unknown, /Update available|Up to date/)
  list.updates[path] = { ...source, version: '2.0' }
  assert.doesNotMatch(renderMods(list, '', false, false, update), /Update available|Up to date/)
})

test('blocked and unreachable repositories do not hide independent results in any locale', async () => {
  globalThis.document = { documentElement: {} }
  const list = fixture()
  const errors = ['Unavailable for legal reasons (HTTP 451).', 'Cannot reach the repository host.']
  const results = [...errors, { available: true, tag: 'v2' }, { available: null, tag: 'rolling' }]
  const checks = new Map()
  list.updates = {}
  list.mods = results.map((result, i) => {
    const path = 'mods/' + i + '.asi'
    const source = { repo: 'owner/mod' + i, version: '1.0' }
    list.updates[path] = source
    checks.set(path, { source, result })
    return { name: i + '.asi', path, folder: 'mods', enabled: true }
  })
  for (const [language] of LAUNCHER_LANGUAGES.slice(1)) {
    await setLanguage(language)
    const html = renderMods(list, '', false, false, { checks })
    assert.equal(html.match(/class="mod-failure"/g).length, 2)
    assert.match(html, /451/)
    for (const error of errors) {
      if (language !== 'en') assert.notEqual(t(error), error)
      assert.ok(html.includes(t(error)))
    }
    assert.ok(html.includes(t('Update available: {0}', 'v2')))
    assert.ok(html.includes(t('Latest release: {0}', 'rolling')))
    assert.doesNotMatch(html, /class="mod-current"|mods-install/)
  }
  await setLanguage('en')
})

test('manual checks isolate failures and discard late replies after refresh', async () => {
  const { runInNewContext } = await import('node:vm')
  const { launcherScript, statements } = await import('./launcher-source.mjs')
  const handler = statements.find(node => node.name?.text === 'checkUpdates' &&
    node.getSourceFile().fileName === 'pages/mods.ts')
  const sources = Object.fromEntries(['blocked', 'offline', 'new', 'unknown'].map(path =>
    [path, { repo: 'owner/' + path, version: '1' }]))
  const checks = new Map()
  const app = {
    mods: { updates: sources }, config: {}, checks, progress: '', modsRequest: 1, structuredClone, t,
    async invoke(command, { path }) {
      assert.equal(command, 'check_mod_update')
      if (path === 'blocked') throw 'Unavailable for legal reasons (HTTP 451).'
      if (path === 'offline') throw 'Cannot reach the repository host.'
      return { source: sources[path], tag: 'v2', available: path === 'new' ? true : null }
    },
  }
  runInNewContext(launcherScript(handler.getText()), app)
  await app.checkUpdates()
  assert.match(checks.get('blocked').result, /451/)
  assert.match(checks.get('offline').result, /Cannot reach/)
  assert.equal(checks.get('new').result.available, true)
  assert.equal(checks.get('unknown').result.available, null)
  const pending = app.checkUpdates()
  ++app.modsRequest
  await pending
  assert.equal(checks.size, 0)
})

test('Mods safely renders every language and keeps file actions tied to their original paths', async () => {
  globalThis.document = { documentElement: {} }
  for (const [language] of LAUNCHER_LANGUAGES.slice(1)) {
    await setLanguage(language)
    const html = renderMods(fixture(), 'other', false, false)
    assert.ok(html.includes(t('Native mods')))
    assert.ok(html.includes(t('Inactive')))
    assert.ok(html.includes(t('Live reload is off.')))
    assert.ok(html.includes('LARP_NO_MODS=1'))
    assert.doesNotMatch(html, /<x>|<script>/)
    assert.match(html, /&lt;x&gt;&amp;\.asi/)
    const switches = inputs(html)
    assert.equal(switches.length, 6)
    assert.deepEqual(switches.map(s => s.includes(' disabled')), [true, false, true, true, false, false])
    const key = switches[1].match(/data-mod="([^"]+)"/)[1]
    assert.deepEqual(JSON.parse(decodeURIComponent(key)), { kind: 'file', path: 'mods/<x>&.asi' })
  }
  await setLanguage('en')
})

test('the active headline excludes shadowed duplicates and conflicting native mods', () => {
  const list = fixture()
  list.noMods = false
  list.mods.push({ name: '<x>&.asi', enabled: true, path: 'other/<x>&.asi', folder: 'other' })
  const html = renderMods(list, 'other', false, false)
  assert.match(html, /<h1[^>]*>Mod profiles<\/h1>/)
  assert.match(html, /1 of 3 mods are on/)
  assert.match(html, /Duplicate name/)
})

test('busy state prevents changes but leaves browsing and refresh available', () => {
  const list = fixture()
  const html = renderMods(list, 'other', false, true)
  assert.ok(inputs(html).every(input => input.includes(' disabled')))
  for (const kind of ['default', 'extra', 'plugins', 'scripts']) assert.ok(html.includes('id="mods-open-' + kind + '"'))
  assert.match(html, /data-action="mods-clear" disabled/)
  assert.match(html, /data-action="mods-browse" disabled/)
  assert.match(html, /data-action="mods-refresh">/)
  assert.match(renderMods({ ...list, vise: null, mods: [] }, '', false, false), /No native mods found/)
})

test('mod profile buttons escape names, highlight one selection and respect locks', () => {
  const profiles = { active: 'Free "Roam" <x>', saved: ['Default', 'Patrol'], pending: false }
  const html = renderMods({ ...fixture(), profiles }, '', false, false)
  assert.equal((html.match(/aria-pressed="true"/g) ?? []).length, 1)
  assert.ok(html.indexOf('>Default<') < html.indexOf('>Patrol<'))
  assert.match(html, /data-name="Free &quot;Roam&quot; &lt;x&gt;"/)
  assert.doesNotMatch(html, /<x>/)
  assert.match(html, /data-action="mods-rename"/)
  assert.match(html, /data-action="mods-delete"/)
  const buttons = renderMods({ ...fixture(), profiles }, '', false, true)
    .match(/<button[^>]*data-action="mods-(?:select|new|rename|delete)"[^>]*>/g)
  assert.equal(buttons.length, 6)
  assert.ok(buttons.every(b => b.includes('disabled')))
  const empty = renderMods({ ...fixture(), mods: [] }, '', false, false)
  assert.doesNotMatch(empty, /mods-delete|mods-rename/)
})

const packages = ['agility', 'sdl', 'dlss', 'dlss-int8', 'dlss-rr', 'dlss-latewarp', 'streamline', 'mfg', 'fsr', 'xess', 'opennr']
  .map(id => ({ id, status: 'Verified' }))
const settings = { upscaler: 'default', generator: 'default', generation: 'off', int8: false, rr: 'off', unlocker: false, frameWarp: 'off' }
test('only recommend packages needed by the selected GPU and features', () => {
  const plan = (vendorId, overrides, arch) => runtimePlan(packages, { vendorId, arch }, { ...settings, ...overrides }).recommended.map(p => p.id)
  assert.deepEqual(plan(0x1002), ['agility', 'sdl', 'fsr'])
  assert.deepEqual(plan(0x1002, { upscaler: 'dlss', generator: 'dlss', generation: '2x', unlocker: true, frameWarp: 'on' }), ['agility', 'sdl', 'fsr'])
  assert.deepEqual(plan(0x8086, { upscaler: 'xess' }), ['agility', 'sdl', 'xess'])
  assert.deepEqual(plan(0x10de, { upscaler: 'off' }), ['agility', 'sdl'])
  assert.deepEqual(plan(0x10de, { rr: 'on', int8: true, frameWarp: 'on', generation: '3x', unlocker: true }, 'ada'),
    ['agility', 'sdl', 'dlss', 'dlss-int8', 'dlss-rr', 'dlss-latewarp', 'streamline', 'mfg'])
  assert.equal(vendor({ vendorId: 0x1002, gpu: 'NVIDIA' }), 'amd')
  assert.equal(vendor({ gpu: 'Intel Arc' }), 'intel')
  assert.equal(vendor(), 'unknown')
})
test('Radeon runs DLSS only when it is chosen, with the runtime that answers it', () => {
  const radeon = { vendorId: 0x1002, arch: 'rdna4', radeonDlss: true }
  const answers = (upscaler, generator, generation, gpu = radeon) => Object.values(providers(gpu, upscaler, generator, generation))
  assert.deepEqual(answers('default', 'default', '2x'), ['fsr', 'fsr'])
  assert.deepEqual(answers('dlss', 'default', '2x'), ['dlss', 'dlss'])
  assert.deepEqual(answers('dlss', 'fsr', '2x'), ['dlss', 'fsr'])
  // DLSS frame generation brings the upscaler with it, but not while it is off.
  assert.deepEqual(answers('fsr', 'dlss', '4x'), ['dlss', 'dlss'])
  assert.deepEqual(answers('default', 'dlss', 'off'), ['fsr', 'fsr'])
  assert.deepEqual(answers('off', 'dlss', '2x'), ['off', 'fsr'])
  // On a Radeon without DLSS, or with the flag on another card, nothing changes.
  assert.deepEqual(answers('dlss', 'dlss', '2x', { vendorId: 0x1002 }), ['fsr', 'fsr'])
  assert.deepEqual(answers('dlss', 'dlss', '2x', { vendorId: 0x8086, radeonDlss: true }), ['fsr', 'fsr'])

  const plan = overrides => runtimePlan(packages, radeon, { ...settings, ...overrides }).recommended.map(p => p.id)
  assert.deepEqual(plan({}), ['agility', 'sdl', 'fsr'])
  assert.deepEqual(plan({ upscaler: 'dlss', rr: 'on', generator: 'dlss', generation: '4x', unlocker: true, frameWarp: 'on' }),
    ['agility', 'sdl', 'dlss', 'dlss-rr', 'streamline', 'opennr'])
  // Frame generation alone needs it as well, FSR beside it or not.
  assert.ok(plan({ generator: 'dlss', generation: '2x' }).includes('opennr'))
  assert.ok(!plan({ upscaler: 'off', generator: 'dlss', generation: '2x' }).includes('opennr'))
  // NeuralHub is kept where the player has it, until they choose otherwise.
  const both = radeonRuntime => runtimePlan(packages, { ...radeon, neuralhub: true }, { ...settings, upscaler: 'dlss', radeonRuntime })
    .recommended.some(p => p.id === 'opennr')
  assert.deepEqual([undefined, 'auto', 'neuralhub', 'built-in'].map(both), [false, false, false, true])
})
test('DLSS providers and openNR warnings track the selected generation path, including Auto', () => {
  for (const [arch, int8, two, multi] of [
    ['ada', false, 'native', 'unlocker'], ['rtx40', true, 'native', 'unlocker'],
    ['blackwell', false, 'native', 'native'], ['rtx50', true, 'native', 'native'],
    ['turing', false, 'unlocker', 'unlocker'], ['rtx20', true, 'int8', 'int8'],
    ['ampere', true, 'int8', 'int8'], ['rtx30', false, 'unlocker', 'unlocker'],
    ['rdna3', true, 'none', 'none'], ['unknown', false, 'none', 'none'], [undefined, true, 'none', 'none'],
  ]) {
    for (const generator of ['default', 'dlss', 'fsr', 'xess']) {
      for (const multiplier of ['off', 'default', '2x', '3x', '4x']) {
        const dlss = ['default', 'dlss'].includes(generator)
        const expected = !dlss || ['off', 'default'].includes(multiplier) ? 'none' : multiplier === '2x' ? two : multi
        const provider = frameGenProvider(arch, int8, multiplier, generator)
        const label = [arch, int8, multiplier, generator].join('/')
        assert.equal(provider, expected, label)
        for (const unlocker of [true, false]) {
          assert.equal(warnNeuralRendering(false, provider, multiplier, unlocker), false, label)
          const warning = expected === 'unlocker' && (unlocker || multiplier === '3x' || multiplier === '4x')
          assert.equal(warnNeuralRendering(true, provider, multiplier, unlocker), warning, label)
        }
      }
    }
  }
})

// The same table as dlss_fg_runtime in the launcher backend.
test('RTX 20/30 load the unlocker only for active DLSS, while INT8 stays available', () => {
  for (const arch of ['turing', 'rtx20', 'ampere', 'rtx30', 'ada', 'rtx40', 'blackwell', 'rtx50', 'rdna3', undefined]) {
    const older = ['turing', 'rtx20', 'ampere', 'rtx30'].includes(arch)
    for (const generator of ['default', 'dlss', 'fsr', 'xess']) {
      for (const rate of ['off', 'default', '2x', '3x', '4x']) {
        const active = !['off', 'default'].includes(rate)
        const dlss = active && ['dlss', 'default'].includes(generator)
        const unlock = dlss && (older || (['ada', 'rtx40'].includes(arch) && rate !== '2x'))
        for (const int8 of [true, false]) {
          const expected = int8 && older && !(active && generator === 'xess') ? 'int8' : unlock ? 'unlocker' : 'none'
          assert.equal(launchHook(arch, int8, rate, generator), expected, [arch, generator, rate, int8].join('/'))
        }
      }
    }
  }
})

test('only the INT8 proxy needs standby packages', () => {
  const fg = ['streamline', 'mfg', 'dlss-int8', 'xess']
  const plan = (arch, overrides, vendorId = 0x10de) => runtimePlan(packages, { vendorId, arch },
    { ...settings, upscaler: 'fsr', unlocker: true, ...overrides }).recommended.map(pkg => pkg.id).filter(id => fg.includes(id))
  for (const arch of ['turing', 'ampere']) {
    for (const generation of ['off', 'default']) {
      assert.deepEqual(plan(arch, { generation }), [], generation)
      assert.deepEqual(plan(arch, { generation, unlocker: false }), [])
      assert.deepEqual(plan(arch, { generation, customUnlocker: true }), [])
      assert.deepEqual(plan(arch, { generation, neuralRendering: true }), [])
      for (const unlocker of [true, false]) {
        assert.deepEqual(plan(arch, { generation, int8: true, neuralRendering: true, unlocker }), ['dlss-int8', 'streamline'])
      }
    }
    assert.deepEqual(plan(arch, { generation: '2x', generator: 'fsr' }), [])
    assert.deepEqual(plan(arch, { generation: '2x', neuralRendering: true }), ['streamline', 'mfg'])
    // Streamline stays out of an XeSS run.
    assert.deepEqual(plan(arch, { generation: '2x', generator: 'xess' }), ['xess'])
  }
  for (const arch of ['ada', 'blackwell', 'unknown', undefined]) {
    assert.deepEqual(plan(arch, {}), [], arch)
    assert.deepEqual(plan(arch, { int8: true }), [], arch)
  }
  assert.deepEqual(plan('ampere', { int8: true }, 0x1002), [])
})

test('FG package recommendations ignore stale unlocker flags and include INT8 even with FSR upscaling', () => {
  for (const [arch, generation, int8, extra] of [
    ['ada', '2x', false, []], ['ada', '3x', false, ['mfg']], ['blackwell', '4x', false, []],
    ['ampere', '2x', true, ['dlss-int8']], ['turing', '2x', false, ['mfg']],
  ]) {
    const gpu = { arch, vendorId: 0x10de }
    const plan = runtimePlan(packages, gpu, { ...settings, upscaler: 'fsr', generation, int8, unlocker: true })
    assert.deepEqual(plan.recommended.map(pkg => pkg.id).filter(id => ['mfg', 'dlss-int8'].includes(id)), extra, arch)
  }
})

test('an installed package with a mismatched hash still needs repair', () => {
  const altered = packages.map(p => ({ ...p, status: p.id === 'fsr' ? 'Installed' : p.id === 'mfg' ? 'Missing' : p.status }))
  const plan = runtimePlan(altered, { vendorId: 0x1002 }, settings)
  assert.deepEqual(plan.pending.map(p => p.id), ['fsr'])
  assert.equal(plan.verified, 2)
})

test('DLSS frame generation alone does not install the DLSS upscaling package', () => {
  for (const upscaler of ['fsr', 'off', 'dlss', 'default']) {
    const plan = runtimePlan(packages, { arch: 'ada', vendorId: 0x10de },
      { ...settings, upscaler, generator: 'dlss', generation: '2x' })
    const ids = plan.recommended.map(pkg => pkg.id)
    assert.equal(ids.includes('streamline'), true)
    assert.equal(ids.includes('dlss'), ['dlss', 'default'].includes(upscaler))
  }
})

test('interrupted switches offer recovery instead of overwriting either profile', () => {
  const profiles = { active: 'Patrol', saved: ['Default'], pending: true }
  const html = renderMods({ ...fixture(), profiles }, '', true, false)
  assert.match(html, /data-action="mods-restore"/)
  assert.doesNotMatch(html, /data-action="mods-(delete|select|new)"/)
  const deleted = renderMods({ ...fixture(), profiles: { active: 'Default', saved: [] } }, '', false, false)
  assert.doesNotMatch(deleted, /Patrol|data-action="mods-delete"/)
})
