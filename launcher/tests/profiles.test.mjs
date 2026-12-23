import assert from 'node:assert/strict'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import ts from 'typescript'
import { launcherScript, statements, withDlss } from './launcher-source.mjs'

const handlers = statements.filter(node => ts.isFunctionDeclaration(node) && [
  'profileLabel', 'profileEditBlocked', 'profileError', 'isBusyProcess', 'editProfile', 'runProfileAction',
  'flushPendingWrites', 'forkDefaultProfile', 'saveConfig', 'isLaunchModified', 'flushSettingWrites',
  'reportSaveFailure', 'manageProfile', 'editModProfile',
].includes(node.name.text))
const script = launcherScript(handlers.map(node => node.getText()).join('\n'))

function fixture() {
  const calls = []
  const launch = { vsync: false, mfgUnlocker: '' }
  const select = { value: 'Next' }
  const app = {
    syncDropdowns() {}, dropdownTarget: field => field,
    calls, select, boot: { defaultLaunch: { ...launch }, platform: {} },
    config: { activeProfile: 'Default', profiles: { 'profile 1': {} }, launch, paths: { dataDir: 'data' } },
    pendingSettingWrites: {}, values: {}, settingsRequest: 0, savingCount: 0,
    definitions: new Map([['frame_rate', { inProfiles: true }], ['controller_speaker', { inProfiles: false }],
      ['controller_remap_cross', { inProfiles: false }], ['controller_remap_circle', { inProfiles: false }]]),
    settingsQueue: Promise.resolve(), configQueue: Promise.resolve(), bindingsQueue: Promise.resolve(),
    window: { clearTimeout() {} }, document: { querySelectorAll: () => [select] },
    t: text => text, tx: text => text, el() {}, structuredClone,
    updateSyncPill() {}, updateChrome() {}, refreshSettings() {}, refreshProfileControls() {},
    renderPane() { calls.push('render') }, clearTrimUndo() { calls.push('clear') },
    setNotice(message) { app.notice = message },
    async invoke(command, args) {
      calls.push(command)
      if (command === 'save_settings') return args.changes
      if (command === 'edit_profile') return [{ ...args.config, activeProfile: args.action.name }, {}]
    },
  }
  runInNewContext(script, withDlss(app))
  return app
}

test('saving a Rain Fix opt-out retains the one-time upgrade marker', async () => {
  const app = fixture()
  app.config.rainFixDefaultV090 = true
  app.boot.defaultLaunch.rainFix = true
  app.config.launch.rainFix = false
  let saved
  app.invoke = async (command, args) => {
    if (command === 'save_config') saved = args.config
  }
  await app.saveConfig()
  assert.equal(saved.launch.rainFix, false)
  assert.equal(saved.rainFixDefaultV090, true)
})

test('changing Default forks on launch or INI edits, leaving global settings and the DLL alone', async () => {
  const launch = fixture()
  launch.boot.defaultLaunch.steadierSound = false
  launch.config.launch.steadierSound = true
  launch.config.launch.mfgUnlocker = 'local.dll'
  await launch.saveConfig()
  assert.equal(launch.config.activeProfile, 'Default')
  launch.config.launch.vsync = true
  await launch.saveConfig()
  assert.equal(launch.config.activeProfile, 'Profile 2')
  const app = fixture()
  app.pendingSettingWrites = { frame_rate: '60' }
  const invoke = app.invoke
  app.invoke = async (command, args) => {
    if (command === 'edit_profile') assert.equal(args.config.activeProfile, 'Profile 2')
    return invoke(command, args)
  }
  await app.editProfile({ kind: 'select', name: 'Next' })
  assert.deepEqual(app.calls, ['save_config', 'save_settings', 'edit_profile', 'clear', 'render'])
  assert.equal(app.config.activeProfile, 'Next')
})

test('controller settings stay out of profiles, so they leave Default alone and save once', async () => {
  const app = fixture()
  const saved = []
  const invoke = app.invoke
  app.invoke = async (command, args) => {
    if (command === 'save_settings') saved.push(args.changes)
    return invoke(command, args)
  }
  const save = async changes => {
    app.calls.length = 0
    app.pendingSettingWrites = changes
    await app.flushSettingWrites()
    return [...app.calls]
  }
  // The first remap: every button of its place, in one write.
  const remap = { controller_remap_cross: 'circle', controller_remap_circle: 'cross' }
  assert.deepEqual(await save(remap), ['save_settings'])
  assert.deepEqual({ ...saved[0] }, remap)
  assert.deepEqual(await save({ controller_speaker: 'off' }), ['save_settings'])
  assert.deepEqual(await save({ frame_rate: 'default', controller_speaker: 'both' }), ['save_settings'])
  assert.equal(app.config.activeProfile, 'Default')
  // One that profiles carry among them, or one this launcher does not know.
  for (const changes of [{ controller_speaker: 'off', frame_rate: '60' }, { newer: 'on' }]) {
    app.config.activeProfile = 'Default'
    assert.deepEqual(await save(changes), ['save_config', 'save_settings'])
    assert.equal(app.config.activeProfile, 'Profile 2')
    assert.deepEqual({ ...saved.at(-1) }, changes)
  }
})

test('a queued save failure aborts the switch and leaves the original selection and Undo intact', async () => {
  const app = fixture()
  app.config.activeProfile = 'Original'
  app.pendingSettingWrites = { frame_rate: '60' }
  app.invoke = async command => { app.calls.push(command); throw new Error('write failed') }
  await app.editProfile({ kind: 'select', name: 'Next' })
  assert.deepEqual(app.calls, ['save_settings'])
  assert.equal(app.select.value, 'Original')
  assert.equal(app.editingProfile, false)
  assert.equal(app.notice, 'Could not save the profile.')
})

test('game, shader preparation, startup, update and concurrent edits block profile actions', async () => {
  for (const busy of [{ process: { kind: 'play', active: true } }, { process: { kind: 'shaders', active: true } },
    { starting: true }, { updateInstalling: true }, { editingProfile: true }, { setupBusy: 'install' }]) {
    const app = Object.assign(fixture(), busy)
    assert.ok(app.profileEditBlocked())
    await app.editProfile({ kind: 'delete' })
    await app.runProfileAction('profile-import')
    assert.deepEqual(app.calls, [])
    assert.equal(app.notice, undefined)
  }
})

test('delete requires confirmation, import errors reset the selector, export waits for pending writes', async () => {
  const app = fixture()
  app.config.activeProfile = 'Original'
  app.confirmAction = async () => false
  await app.runProfileAction('profile-delete')
  assert.deepEqual(app.calls, [])
  app.open = async () => 'bad.json'
  const invoke = app.invoke
  app.invoke = async () => { throw 'invalid-profile' }
  await app.runProfileAction('profile-import')
  assert.match(app.notice, /256 KiB/)
  assert.equal(app.select.value, 'Original')
  app.invoke = invoke
  app.save = async options => options.defaultPath
  app.pendingSettingWrites = { frame_rate: '60' }
  await app.runProfileAction('profile-export')
  assert.deepEqual(app.calls, ['save_settings', 'export_profile'])
  assert.equal(app.notice, 'Profile exported.')
})

test('invisible names stay in the editor, while Unicode names keep their shaping characters', async () => {
  for (const kind of ['create', 'rename']) {
    const app = fixture()
    app.config.activeProfile = 'Original'
    for (const name of ['\u200b', '\ufeff', ' \u202e\u2066\u2069 ', '\u200c\u200d\ufe0f', '\u00ad\u034f\u3164\u2800']) {
      await app.editProfile({ kind, name })
      assert.equal(app.notice, 'Use a profile name of 1 to 40 characters.')
      assert.equal(app.config.activeProfile, 'Original')
      assert.deepEqual(app.calls, [])
    }
    const name = 'می\u200cخواهم'
    await app.editProfile({ kind, name })
    assert.equal(app.config.activeProfile, name)
    assert.equal(app.notice, undefined)
  }
})

test('import explains an invalid root and accepts the filename chosen by the backend on retry', async () => {
  const app = fixture()
  app.open = async () => 'Filename.json'
  app.invoke = async () => { throw 'profile-root' }
  await app.runProfileAction('profile-import')
  assert.equal(app.notice, 'The profile must be a JSON object.')
  assert.equal(app.select.value, 'Default')
  app.invoke = async (command, { config, action }) => {
    assert.equal(command, 'edit_profile')
    assert.equal(action.name, 'Filename.json')
    return [{ ...config, activeProfile: 'Filename' }, {}]
  }
  await app.runProfileAction('profile-import')
  assert.equal(app.select.value, 'Filename')
  assert.equal(app.notice, undefined)
})

test('a profile swap waits for a machine-local DLL path still being validated on blur', async () => {
  const app = fixture()
  const validation = Promise.withResolvers()
  app.pendingPaths = new Set([validation.promise])
  const invoke = app.invoke
  let path
  app.invoke = async (command, args) => {
    path = args.config.launch.mfgUnlocker
    return invoke(command, args)
  }
  const swap = app.editProfile({ kind: 'select', name: 'Next' })
  await new Promise(resolve => setImmediate(resolve))
  assert.deepEqual(app.calls, [])
  app.config.launch.mfgUnlocker = 'new-local.dll'
  validation.resolve(true)
  await swap
  assert.equal(path, 'new-local.dll')
  assert.equal(app.config.activeProfile, 'Next')
})

test('mod switches queue behind saves, require delete confirmation and preserve config on rollback', async () => {
  const app = fixture()
  app.mods = { profiles: { active: 'Default', saved: ['Patrol'] } }
  app.modsLocked = () => false
  app.changeMods = async action => action()
  app.profileText = app.t
  app.config.launch.disableNativeMods = false
  app.configQueue = Promise.resolve().then(() => app.calls.push('saved'))
  app.invoke = async (command, { active, action, config }) => {
    assert.equal(command, 'edit_mod_profile')
    assert.equal(active, app.mods.profiles.active)
    assert.equal(app.editingProfile, true)
    assert.ok(!Object.hasOwn(config, 'modProfiles'))
    app.calls.push(action.kind)
    if (action.kind === 'select' && action.name === 'Default') throw Error('rollback')
    return { launch: { disableNativeMods: action.kind !== 'delete' }, activeProfile: 'stale' }
  }
  await app.manageProfile('mods-select', 'Patrol')
  assert.deepEqual(app.calls, ['saved', 'select'])
  assert.equal(app.config.launch.disableNativeMods, true)
  assert.equal(app.config.activeProfile, 'Default')
  app.mods.profiles = { active: 'Patrol', saved: ['Default'] }
  await assert.rejects(app.manageProfile('mods-select', 'Default'), /rollback/)
  assert.equal(app.config.launch.disableNativeMods, true)
  assert.equal(app.editingProfile, false)
  app.confirmAction = async () => false
  await app.manageProfile('mods-delete')
  assert.deepEqual(app.calls, ['saved', 'select', 'select'])
  app.confirmAction = async () => true
  await app.manageProfile('mods-delete')
  assert.equal(app.calls.at(-1), 'delete')
  assert.equal(app.config.launch.disableNativeMods, false)
  assert.equal(app.editingProfile, false)
})
