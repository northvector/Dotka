import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { Script } from 'node:vm'
import test from 'node:test'
import ts from 'typescript'
import * as controls from '../src/controls.ts'
import { allRemapFields, controllerGroups, edgeFields, padActions, remapFields, remapFieldsOf } from '../src/controls.ts'
import { launcherScript, modules } from './launcher-source.mjs'

const page = modules.find(file => file.fileName.endsWith('pages/remap.ts'))
const own = page.statements.filter(node => !ts.isImportDeclaration(node) && !ts.isExportDeclaration(node))
const script = new Script(launcherScript(own.map(node => node.getText().replace(/^export /, '')).join('\n') +
  '\nObject.assign(globalThis, { buttons, remapTargets, pressing, remapActionMoved, remapDefaultName, renderRemapNote, renderRemapControl,' +
  ' renderRemapRow, padIcon, padLook, resetRemap, resetRemapAction, heldButtons, startRemapCapture, cancelRemapCapture, ownSet, arrow })'))
const read = path => readFileSync(new URL(path, import.meta.url), 'utf8').replaceAll('\r\n', '\n')
const runtime = read('../../crates/larp-game/src/settings.rs')
const f10 = read('../../crates/larp-hle/src/settings/menu/catalog.rs')

function run(values = {}) {
  const t = (text, ...args) => args.reduce((all, arg, at) => all.replace(`{${at}}`, arg), text)
  const context = {
    t, tx: t, esc: String, icons: {}, ...controls, values, pendingSettingWrites: {}, definitions: new Map(allRemapFields.map(key => [key, {}])),
    settingValue: key => context.pendingSettingWrites[key] ?? context.values[key] ?? 'default', drawn: 0, drawSettingsTabContent: () => context.drawn++,
    refreshSettingsViewPreservingFocus: () => context.drawn++, settingsRequest: 0,
    flushed: [], flushSettingWrites: async label => { context.flushed.push([label, { ...context.pendingSettingWrites }]); context.pendingSettingWrites = {} },
    pads: [], navigator: { getGamepads: () => context.pads }, ticks: [], setTimeout: tick => context.ticks.push(tick),
    clock: 0, Date: { now: () => context.clock }, bindingsState: undefined,
    notices: [], setNotice: (text, error) => context.notices.push([text, error]), console: { warn() {} },
  }
  script.runInNewContext(context)
  return context
}
const plain = value => JSON.parse(JSON.stringify(value))
const short = key => key.replace(/^controller_remap_((drive|boat|fly|drone)_)?/, '')
// What settings.ini says each button of a set presses, by the button.
const saved = (s, set = 'foot') => Object.fromEntries(remapFieldsOf(set).flatMap(key => s.values[key] ? [[short(key), s.values[key]]] : []))
// The rows of the actions used here.
const SPRINT = 'pad:0', JUMP = 'pad:1', CROUCH = 'pad:2', ENTER = 'pad:4', RELOAD = 'pad:9', HANDBRAKE = 'pad:14', BOAT_JUMP = 'pad:32'
const SWIM = 'pad:37', PHONE = 'pad:38'

test('the launcher knows the same buttons as the game, and F10\'s actions in its groups and order', () => {
  const choices = [...runtime.match(/const ANY_BUTTON[\s\S]*?\];/)[0].matchAll(/c\("([^"]+)"/g)].map(match => match[1])
  assert.deepEqual(plain(run().buttons.map(([name]) => name)), choices)
  // On foot first, then each seat's, as the game keeps them.
  const keys = [...runtime.matchAll(/key: "(controller_remap_\w+)"/g)].map(match => match[1])
  assert.deepEqual(allRemapFields, keys)
  assert.deepEqual(keys.slice(0, 16), remapFields)
  // Every action once, in F10's groups (the sections test compares them), then the Edge buttons.
  assert.deepEqual(controllerGroups.flatMap(group => group.keys), [...padActions.map((_, at) => 'pad:' + at), ...edgeFields])
  assert.match(f10, /const SWIMMING: &str = "Swimming uses your On foot buttons\. Changing one here changes it on foot too\.";/)
  // The Edge buttons of the game, all on the page.
  const all = [...runtime.matchAll(/key: "(controller_edge_\w+)"/g)].map(match => match[1]).sort()
  assert.deepEqual([...edgeFields].sort(), all)
})

test('nothing chosen or nonsense leaves every action on its own button', () => {
  for (const value of [undefined, 'default', 'off', 'cross', '17', '<b>']) {
    const s = run(value === undefined ? {} : Object.fromEntries(remapFields.map(key => [key, value])))
    for (const set of ['foot', 'drive', 'boat', 'fly', 'drone']) {
      assert.deepEqual(plain(s.remapTargets(s.settingValue, set)), remapFields.map((_, at) => at), `${value} ${set}`)
    }
    assert.ok(padActions.every((_, at) => !s.remapActionMoved('pad:' + at)))
    if (value === undefined || value === 'default') assert.match(s.renderRemapNote(), /data-action="reset-remap" disabled/)
  }
})

// A controller of the Gamepad API: `id` as Windows names it, holding these of
// its standard buttons, L2 pulled `pull`, last used at `timestamp`.
function gamepad(ids = [], pull = 0, id = 'Xbox 360 Controller (XInput STANDARD GAMEPAD)', timestamp = 0) {
  const buttons = Array.from({ length: 18 }, (_, at) => ({ pressed: ids.includes(at), value: ids.includes(at) ? 1 : 0 }))
  buttons[6] = { pressed: pull > 0.1, value: pull }
  return { connected: true, mapping: 'standard', buttons, id, timestamp }
}
const dualsense = (timestamp = 0) => gamepad([], 0, 'DualSense Wireless Controller (STANDARD GAMEPAD Vendor: 054c Product: 0ce6)', timestamp)
const bluetooth = (timestamp = 0) => gamepad([], 0, 'Wireless Controller (STANDARD GAMEPAD Vendor: 054c Product: 0ce6)', timestamp)
const xbox = (timestamp = 0) => gamepad([], 0, 'Xbox 360 Controller (XInput STANDARD GAMEPAD)', timestamp)

test('the buttons look like those of the pad in use, PlayStation ones with none', () => {
  const s = run()
  assert.equal(s.padLook([], null), 'playstation')
  assert.equal(s.padLook([null], false), 'playstation')
  // A DualSense by cable or Bluetooth, or as the core sees it (the launcher
  // does not ask it: the page passes null).
  assert.equal(s.padLook([dualsense()], null), 'playstation')
  assert.equal(s.padLook([bluetooth()], null), 'playstation')
  assert.equal(s.padLook([], true), 'playstation')
  // An Xbox or other pad.
  assert.equal(s.padLook([xbox()], null), 'xbox')
  assert.equal(s.padLook([gamepad([], 0, 'Generic USB Joystick')], false), 'xbox')
  // Both: the one used last, at once.
  assert.equal(s.padLook([xbox(5), dualsense(9)], null), 'playstation')
  assert.equal(s.padLook([xbox(12), dualsense(9)], null), 'xbox')
  assert.equal(s.padLook([xbox(12)], true), 'xbox')
  // A pad that is gone does not count.
  assert.equal(s.padLook([{ ...xbox(12), connected: false }], null), 'playstation')
})

test('a row shows the icons of the buttons that do its action, both where two do', () => {
  const s = run()
  const control = key => s.renderRemapControl(key, 'id', false)
  assert.match(control(SPRINT), /data-remap-capture="pad:0"/)
  assert.match(control(SPRINT), /data-pad-icons="0" data-look="playstation"><svg class="pad-icon"/)
  assert.match(control(SPRINT), /<span class="pad-names">Cross \/ A<\/span>/)
  assert.match(control(HANDBRAKE), /data-pad-icons="0"/)
  assert.match(control(PHONE), /data-pad-icons="10"/)
  s.pads = [xbox()]
  assert.match(control(SPRINT), /data-look="xbox"><svg[^]*>A<\/text><\/svg><\/span>/)
  s.pads = [dualsense()]
  assert.doesNotMatch(control(SPRINT), /<\/text>/)
  // L3 pressing Cross as well: Sprint shows both, Crouch none. The seats,
  // with nothing of their own, show the same.
  s.values.controller_remap_l3 = 'cross / A'
  assert.match(control(SPRINT), /data-pad-icons="0 8"/)
  assert.match(control(SPRINT), /Cross \/ A, L3 \/ LS/)
  assert.match(control(CROUCH), /data-pad-icons="" data-look="playstation">None</)
  assert.match(control(HANDBRAKE), /data-pad-icons="0 8"/)
  assert.match(control(SWIM), /data-pad-icons="0 8"/)
  assert.ok(s.remapActionMoved(SPRINT) && s.remapActionMoved(CROUCH) && s.remapActionMoved(HANDBRAKE))
  assert.ok(!s.remapActionMoved(JUMP))
  // The row: the action's name, its reset the action's.
  const row = s.renderRemapRow(SPRINT)
  assert.match(row, /class="setting-row is-modified" data-row-key="pad:0"/)
  assert.match(row, /<label class="setting-label" for="setting-pad-0">Sprint \/ Confirm<\/label>/)
  assert.match(row, /data-revert-kind="remap" data-revert-key="pad:0"/)
  assert.match(row, /id="setting-pad-0" data-remap-capture="pad:0"/)
  assert.doesNotMatch(row, /setting-desc/)
  assert.doesNotMatch(s.renderRemapRow(JUMP), /is-modified/)
  assert.match(s.renderRemapRow('pad:22'), />Throttle \/ Accelerate</)
  // What the inspector's reset says it goes back to.
  assert.equal(s.remapDefaultName(SPRINT), 'Cross / A')
  assert.equal(s.remapDefaultName('pad:22'), 'R2 / RT')
  assert.equal(s.remapDefaultName('dsInput'), '')
  // Listening.
  s.capturingRemap = SPRINT
  assert.match(control(SPRINT), /Press a controller button…[^]*data-remap-cancel/)
})

test('every button has a PlayStation and an Xbox picture, and the D-pad points where it is pressed', () => {
  const s = run()
  for (let at = 0; at < 16; at++) {
    const ps = s.padIcon(at, 'playstation'), xb = s.padIcon(at, 'xbox')
    for (const icon of [ps, xb]) assert.match(icon, /^<svg class="pad-icon" viewBox="0 0 \d+ 24" [^>]*aria-hidden="true"[^]*<\/svg>$/, String(at))
    if (at < 10 || at >= 14) assert.notEqual(ps, xb, String(at))
  }
  assert.match(s.padIcon(4, 'playstation'), />L1</)
  assert.match(s.padIcon(7, 'xbox'), />RT</)
  assert.match(s.padIcon(9, 'xbox'), />RS</)
  assert.match(s.padIcon(15, 'playstation'), /viewBox="0 0 40 24"/)
  // One light arrow, out from the middle to the side pressed; three dim arms.
  const tip = at => s.arrow(at).slice(1, -1).split('L')[3].split(' ').map(Number)
  assert.deepEqual(tip(10), [12, 3.2])
  assert.deepEqual(tip(11), [12, 20.8])
  assert.deepEqual(tip(12), [3.2, 12])
  assert.deepEqual(tip(13), [20.8, 12])
  for (let at = 10; at < 14; at++) {
    const icon = s.padIcon(at, 'playstation')
    assert.equal(icon.match(/fill="#f2f2f5"/g).length, 1, String(at))
    assert.equal(icon.match(/fill="#3e3e48"/g).length, 3, String(at))
    assert.ok(icon.includes(s.arrow(at)), String(at))
  }
})

test('the controller buttons are read in the order of the rows', () => {
  const s = run()
  assert.deepEqual([...s.heldButtons([])], [])
  assert.deepEqual([...s.heldButtons([gamepad([0, 3, 9, 12])])].sort((a, b) => a - b), [0, 3, 10, 14])
  // Xbox View and the DualSense touchpad are the same row.
  assert.deepEqual([...s.heldButtons([gamepad([8])])], [15])
  assert.deepEqual([...s.heldButtons([gamepad([17])])], [15])
  assert.deepEqual([...s.heldButtons([gamepad([], 0.3)])], [])
  assert.deepEqual([...s.heldButtons([gamepad([], 0.6)])], [6])
  assert.deepEqual([...s.heldButtons([null, { ...gamepad([0]), mapping: '' }])], [])
})

test('an action row binds the next button pressed, Circle too, and swaps like F10; 5 seconds or Escape cancel', () => {
  const s = run()
  const step = () => s.ticks.splice(0).forEach(tick => tick())
  // Sprint onto Triangle: Triangle's Enter vehicle goes to Cross. Cross still
  // held from before is not the new button.
  s.pads = [gamepad([0])]
  s.startRemapCapture(SPRINT)
  assert.equal(s.capturingRemap, SPRINT)
  step()
  s.pads = [gamepad([])]
  step()
  s.pads = [gamepad([3])]
  step()
  assert.deepEqual(saved(s), { cross: 'triangle / Y', triangle: 'cross / A' })
  const [label, written] = s.flushed.at(-1)
  assert.equal(label, 'Sprint / Confirm: Triangle / Y')
  assert.deepEqual(remapFields.filter(key => key in written).map(short).sort(), ['cross', 'triangle'])
  // On foot alone: each seat keeps the buttons it had, as its own from now on.
  for (const set of ['drive', 'boat', 'fly', 'drone']) {
    assert.equal(Object.keys(saved(s, set)).length, 16, set)
    assert.equal(saved(s, set).cross, 'cross / A', set)
    assert.equal(saved(s, set).triangle, 'triangle / Y', set)
  }
  assert.match(s.renderRemapControl(HANDBRAKE, 'id', false), /data-pad-icons="0"/)
  assert.equal(s.capturingRemap, null)
  assert.equal(s.ticks.length, 0)
  // Circle binds like any other button: Sprint onto Circle, Reload onto Triangle.
  s.pads = [gamepad([])]
  s.startRemapCapture(SPRINT)
  s.pads = [gamepad([1])]
  step()
  assert.deepEqual(saved(s), { cross: 'triangle / Y', circle: 'cross / A', triangle: 'circle / B' })
  // Back on its own button: Cross does Sprint, Enter vehicle goes to Circle.
  s.pads = [gamepad([])]
  s.startRemapCapture(SPRINT)
  s.pads = [gamepad([0])]
  step()
  assert.deepEqual(saved(s), { circle: 'triangle / Y', triangle: 'circle / B' })
  assert.equal(s.flushed.at(-1)[1].controller_remap_cross, 'default')
  // Nothing pressed for 5 seconds cancels.
  const writes = s.flushed.length
  s.pads = [gamepad([])]
  s.startRemapCapture(SPRINT)
  s.clock = 4999
  step()
  assert.equal(s.capturingRemap, SPRINT)
  s.clock = 5000
  step()
  assert.equal(s.capturingRemap, null)
  assert.equal(s.ticks.length, 0)
  s.clock = 0
  // So does Escape, and another row's listening ends the first.
  s.startRemapCapture(SPRINT)
  s.startRemapCapture(PHONE)
  s.cancelRemapCapture()
  s.pads = [gamepad([0])]
  step()
  assert.equal(s.capturingRemap, null)
  assert.equal(s.flushed.length, writes)
})

test('a controller that cannot be read ends the capture and says why', () => {
  const absent = 'This system does not report controllers to the launcher. Change buttons in the game menu instead.'
  const unreadable = 'The controller could not be read. Change buttons in the game menu instead.'
  const step = s => s.ticks.splice(0).forEach(tick => tick())
  // WebKitGTK without the Gamepad API.
  let s = run()
  s.navigator = {}
  s.startRemapCapture(SPRINT)
  assert.equal(s.capturingRemap, null)
  assert.deepEqual(plain(s.notices), [[absent, true]])
  assert.equal(s.ticks.length, 0)
  // Reading throws, at once or later.
  for (const later of [false, true]) {
    s = run()
    const broken = () => { throw new Error('gone') }
    if (!later) s.navigator.getGamepads = broken
    s.startRemapCapture(SPRINT)
    s.navigator.getGamepads = broken
    step(s)
    assert.equal(s.capturingRemap, null)
    assert.deepEqual(plain(s.notices), [[unreadable, true]])
    assert.equal(s.ticks.length, 0)
  }
  // One whose buttons are not told apart: said after the 5 seconds.
  s = run()
  s.pads = [{ ...gamepad([0]), mapping: '' }]
  s.startRemapCapture(SPRINT)
  step(s)
  assert.equal(s.capturingRemap, SPRINT)
  s.clock = 5000
  step(s)
  assert.equal(s.capturingRemap, null)
  assert.deepEqual(plain(s.notices), [[unreadable, true]])
  assert.equal(s.flushed.length, 0)
})

test('an aircraft\'s yaw and fire rows follow Aircraft bumper yaw, as in F10', () => {
  const s = run()
  const icons = key => s.renderRemapControl(key, 'id', false).match(/data-pad-icons="([^"]*)"/)[1]
  const rows = ['pad:22', 'pad:23', 'pad:24', 'pad:25', 'pad:26', 'pad:27']
  assert.deepEqual(rows.map(icons), ['7', '2', '1', '5', '8', '3'])
  s.bindingsState = { nativeActions: true, aircraftBumperYaw: true }
  assert.deepEqual(rows.map(icons), ['7', '4', '5', '0', '8', '3'])
  assert.equal(s.remapDefaultName('pad:25'), 'Cross / A')
  assert.equal(icons(SPRINT), '0')
  assert.ok(rows.every(key => !s.remapActionMoved(key)))
  // Fire onto R2 there: Cross takes the throttle.
  s.startRemapCapture('pad:25')
  s.pads = [gamepad([7])]
  s.ticks.splice(0).forEach(tick => tick())
  assert.deepEqual([saved(s, 'fly').r2, saved(s, 'fly').cross], ['cross / A', 'R2 / RT'])
  // Without Extra PC keys the game does not move them.
  s.bindingsState = { nativeActions: false, aircraftBumperYaw: true }
  assert.equal(s.remapDefaultName('pad:25'), 'R1 / RB')
  // The same buttons as F10's.
  const moved = [...f10.match(/fn with_bumper_yaw[\s\S]*?\n    }\n/)[0].matchAll(/\(Some\(Set::Fly\), (\d+)\) => (\d+)/g)].map(m => [m[1], m[2]].map(Number))
  assert.deepEqual(moved, [[2, 4], [1, 5], [5, 0]])
})

test('each seat binds apart, and a row of every seat binds in all', () => {
  const s = run({ controller_remap_l3: 'cross / A' })
  const step = () => s.ticks.splice(0).forEach(tick => tick())
  const bind = (key, button) => {
    s.pads = [gamepad([])]
    s.startRemapCapture(key)
    s.pads = [gamepad([button])]
    step()
  }
  // Handbrake onto Square, in a car alone: Jump there goes to Cross and L3.
  bind(HANDBRAKE, 2)
  assert.equal(s.flushed.at(-1)[0], 'Handbrake: Square / X')
  assert.match(s.renderRemapControl(HANDBRAKE, 'id', false), /data-pad-icons="2"/)
  assert.deepEqual([saved(s, 'drive').square, saved(s, 'drive').cross, saved(s, 'drive').l3], ['cross / A', 'square / X', 'square / X'])
  assert.deepEqual(saved(s), { l3: 'cross / A' })
  assert.match(s.renderRemapControl(SPRINT, 'id', false), /data-pad-icons="0 8"/)
  assert.match(s.renderRemapControl(SWIM, 'id', false), /data-pad-icons="0 8"/)
  assert.match(s.renderRemapControl(BOAT_JUMP, 'id', false), /data-pad-icons="2"/)
  // The phone onto D-pad down (the Gamepad API's 13), in every seat: quick
  // navigation goes up.
  bind(PHONE, 13)
  for (const set of ['foot', 'drive', 'boat', 'fly', 'drone']) {
    assert.deepEqual([saved(s, set).up, saved(s, set).down], ['d-pad down', 'd-pad up'], set)
  }
  assert.match(s.renderRemapControl(PHONE, 'id', false), /data-pad-icons="11"/)
  assert.match(s.renderRemapControl('pad:39', 'id', false), /data-pad-icons="10"/)
  // Its reset, in every seat too; the handbrake stays where it is.
  s.resetRemapAction(PHONE)
  for (const set of ['foot', 'drive', 'boat', 'fly', 'drone']) assert.equal(saved(s, set).up ?? 'd-pad up', 'd-pad up', set)
  assert.match(s.renderRemapControl(HANDBRAKE, 'id', false), /data-pad-icons="2"/)
})

test('an action\'s reset puts it back on its own button, and a doubled button is undone', () => {
  const s = run({ controller_remap_cross: 'circle / B', controller_remap_circle: 'cross / A', controller_edge_left_paddle: 'cross / A' })
  s.resetRemapAction(RELOAD)
  assert.deepEqual(saved(s), {})
  assert.equal(s.values.controller_edge_left_paddle, 'cross / A')
  assert.equal(s.flushed.at(-1)[0], 'Reload / Cancel: Default')
  // L3 pressing Cross too: Crouch goes back on L3, Sprint stays on Cross.
  s.values.controller_remap_l3 = 'cross / A'
  s.resetRemapAction(CROUCH)
  assert.deepEqual(saved(s), {})
  s.values.controller_remap_l3 = 'cross / A'
  s.resetRemapAction(SPRINT)
  assert.deepEqual(saved(s), {})
  // In a seat: its own, written out, and on foot nothing moves.
  s.values.controller_remap_drive_cross = 'square / X'
  s.values.controller_remap_drive_square = 'cross / A'
  s.values.controller_remap_l1 = 'R1 / RB'
  s.resetRemapAction(HANDBRAKE)
  assert.equal(saved(s, 'drive').cross, 'cross / A')
  assert.equal(saved(s, 'drive').square, 'square / X')
  assert.deepEqual(saved(s), { l1: 'R1 / RB' })
  // Nothing to do writes nothing.
  const writes = s.flushed.length
  s.resetRemapAction(JUMP)
  s.resetRemapAction(ENTER)
  assert.equal(s.flushed.length, writes)
})

test('remaps made before stay as they were, shown by action, in every seat', () => {
  // As the old rows saved them: Cross pressing Square, Square pressing Cross.
  const s = run({ controller_remap_cross: 'square / X', controller_remap_square: 'cross / A' })
  assert.match(s.renderRemapControl(SPRINT, 'id', false), /data-pad-icons="2"/)
  assert.match(s.renderRemapControl(JUMP, 'id', false), /data-pad-icons="0"/)
  assert.match(s.renderRemapControl(HANDBRAKE, 'id', false), /data-pad-icons="2"/)
  assert.match(s.renderRemapControl(BOAT_JUMP, 'id', false), /data-pad-icons="0"/)
  assert.ok(!s.ownSet(s.settingValue, 'drive'))
  assert.deepEqual(saved(s), { cross: 'square / X', square: 'cross / A' })
  assert.equal(s.flushed.length, 0)
})

test('reset gives back every button of every seat and nothing else', async () => {
  const s = run({ controller_remap_cross: 'circle / B', controller_remap_fly_r2: 'cross / A', controller_edge_left_paddle: 'cross / A' })
  assert.doesNotMatch(s.renderRemapNote(), /disabled/)
  await s.resetRemap()
  assert.deepEqual(plain(s.values), { controller_edge_left_paddle: 'cross / A' })
  assert.deepEqual(plain(s.flushed.at(-1)[1]), Object.fromEntries(allRemapFields.map(key => [key, 'default'])))
  assert.equal(s.drawn, 1)
  assert.match(s.renderRemapNote(), /disabled/)
})
