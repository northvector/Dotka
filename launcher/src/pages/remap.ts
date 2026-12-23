import { allRemapFields, icons, padActionOf, remapFieldsOf, remapSets, type PadAction, type RemapSet } from '../controls'
import { setNotice } from '../feedback'
import { t } from '../i18n'
import { flushSettingWrites } from '../persistence'
import { settingValue, tx } from '../render'
import { state } from '../state'
import { esc } from '../ui'
import { views } from '../views'

// What settings.ini calls each button, in the order of remapFields.
const buttons: [string][] = [
  ['cross / A'], ['circle / B'], ['square / X'], ['triangle / Y'],
  ['L1 / LB'], ['R1 / RB'], ['L2 / LT'], ['R2 / RT'],
  ['L3 / LS'], ['R3 / RS'],
  ['d-pad up'], ['d-pad down'], ['d-pad left'], ['d-pad right'],
  ['options / Menu'], ['touchpad click / View'],
]

// Create does what the touchpad click does: both are an Xbox controller's View.
const named = (button: string) => t(button === 'touchpad click / View' ? 'Create / Touchpad click / View'
  : button.charAt(0).toUpperCase() + button.slice(1))

/** The action of a row key. "Aircraft bumper yaw" moves an aircraft's yaw and
 * fire to other buttons, and the rows follow, as in F10. */
function actionOf(key: string): PadAction | undefined {
  const action = padActionOf(key)
  const bindings = state.bindingsState
  if (action?.set !== 'fly' || !bindings?.nativeActions || !bindings.aircraftBumperYaw) return action
  return { ...action, button: ({ 2: 4, 1: 5, 5: 0 } as Record<number, number>)[action.button] ?? action.button }
}

/** Whether `set` has a choice of its own: else it does what is chosen on foot. */
export function ownSet(value: (key: string) => string, set: RemapSet): boolean {
  return set === 'foot' || remapFieldsOf(set).some(key => value(key) !== 'default')
}

/** What each button presses in `set`, itself where nothing valid is chosen. A
 * set with nothing chosen does what is chosen on foot. */
export function remapTargets(value: (key: string) => string, set: RemapSet = 'foot'): number[] {
  return remapFieldsOf(ownSet(value, set) ? set : 'foot').map((key, own) => {
    const to = buttons.findIndex(([name]) => name === value(key))
    return to < 0 ? own : to
  })
}

/** The buttons that press `action` (a place in remapFields), as F10 shows them. */
export function pressing(targets: number[], action: number): number[] {
  return targets.flatMap((press, from) => press === action ? [from] : [])
}

/** The sets an action is done in: its own, or all alike. */
const setsOf = (action: PadAction): RemapSet[] => action.set ? [action.set] : remapSets

/** The buttons that do the action of row `key` now: on foot for one of every set. */
export function pressingAction(key: string): number[] {
  const action = actionOf(key)
  return action ? pressing(remapTargets(settingValue, action.set ?? 'foot'), action.button) : []
}

/** Whether the action of the row of `key` is no longer on its own button alone, in any of its sets. */
export function remapActionMoved(key: string): boolean {
  const action = actionOf(key)
  if (!action) return false
  return setsOf(action).some(set => {
    const by = pressing(remapTargets(settingValue, set), action.button)
    return by.length !== 1 || by[0] !== action.button
  })
}

/** The button that does the action of row `key` by default. */
export function remapDefaultName(key: string): string {
  const action = actionOf(key)
  return action ? named(buttons[action.button][0]) : ''
}

export function renderRemapNote(): string {
  return `<div class="remap-note">
    <p class="setting-desc">${tx('The button for each action while you play. Click it, then press the new button on the controller: its old button takes what the new one did. Esc or 5 seconds cancels. Menus, the map and F10 stay normal.')}</p>
    <button type="button" class="btn sm" data-action="reset-remap"${allRemapFields.every(key => settingValue(key) === 'default') ? ' disabled' : ''}>${icons.revert}<span>${tx('Reset all buttons')}</span></button>
  </div>`
}

export type PadLook = 'playstation' | 'xbox'

// As F10 and the pad's own prompts draw the buttons.
const DARK = '#1b1b21', RIM = '#5a5a66', LIGHT = '#f2f2f5', DIM = '#3e3e48'
const faceColors: Record<PadLook, string[]> = {
  playstation: ['#7cb2f0', '#f06a78', '#e096d8', '#52d1a8'],
  xbox: ['#6cc24a', '#f0554a', '#4a96f0', '#f2c23a'],
}
const svg = (width: number, body: string) =>
  `<svg class="pad-icon" viewBox="0 0 ${width} 24" width="${width}" height="24" aria-hidden="true" focusable="false">${body}</svg>`
const disc = `<circle cx="12" cy="12" r="11.2" fill="${DARK}" stroke="${RIM}" stroke-width="1.2"/>`
const plate = (width: number) =>
  `<rect x="0.6" y="0.6" width="${width - 1.2}" height="22.8" rx="7" fill="${DARK}" stroke="${RIM}" stroke-width="1.2"/>`
const word = (x: number, text: string, size: number, fill = LIGHT) =>
  `<text x="${x}" y="12" dy="0.36em" text-anchor="middle" font-size="${size}" font-weight="700" font-family="system-ui, sans-serif" fill="${fill}">${text}</text>`
const lines = (from: number, to: number) =>
  [8, 12, 16].map(y => `<path d="M${from} ${y}H${to}" stroke="${LIGHT}" stroke-width="1.8" stroke-linecap="round"/>`).join('')

/** The D-pad arm of button `at` (10 to 13: up, down, left, right) as an arrow
 * from the middle of a 24 wide picture out, as F10's. */
export function arrow(at: number): string {
  const r = 11
  const [along, across] = ([[[0, -1], [1, 0]], [[0, 1], [-1, 0]], [[-1, 0], [0, -1]], [[1, 0], [0, 1]]] as const)[at - 10]
  const shaft = r * 0.2, head = r * 0.42, base = r * 0.3, tip = r * 0.8, back = -r * 0.14
  const corners = [[back, -shaft], [base, -shaft], [base, -head], [tip, 0], [base, head], [base, shaft], [back, shaft]]
  const point = ([t, s]: number[]) => [12 + along[0] * t + across[0] * s, 12 + along[1] * t + across[1] * s]
    .map(n => +n.toFixed(2)).join(' ')
  return 'M' + corners.map(point).join('L') + 'Z'
}

/** The picture of button `at` (a place in remapFields) on a pad of `look`. */
export function padIcon(at: number, look: PadLook): string {
  const ps = look === 'playstation'
  if (at < 4) {
    const color = faceColors[look][at]
    if (!ps) return svg(24, disc + word(12, 'ABXY'[at], 13, color))
    const stroke = `fill="none" stroke="${color}" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"`
    return svg(24, disc + [
      `<path d="M7.6 7.6l8.8 8.8M16.4 7.6l-8.8 8.8" ${stroke}/>`,
      `<circle cx="12" cy="12" r="5" ${stroke}/>`,
      `<rect x="7.6" y="7.6" width="8.8" height="8.8" ${stroke}/>`,
      `<path d="M12 6.6 17.3 15.8H6.7Z" ${stroke}/>`,
    ][at])
  }
  if (at < 8) return svg(34, plate(34) + word(17, (ps ? ['L1', 'R1', 'L2', 'R2'] : ['LB', 'RB', 'LT', 'RT'])[at - 4], 11))
  if (at < 10) return svg(24, disc + word(12, (ps ? ['L3', 'R3'] : ['LS', 'RS'])[at - 8], 10))
  if (at < 14) {
    // Up, down, left, right: the other arms small and dim, the one pressed a
    // light arrow out to the rim, as F10 draws it.
    const arms = ['M10.3 4.8h3.4V12h-3.4z', 'M10.3 12h3.4v7.2h-3.4z', 'M4.8 10.3H12v3.4H4.8z', 'M12 10.3h7.2v3.4H12z']
    return svg(24, disc + arms.map((d, arm) => arm === at - 10 ? '' : `<path d="${d}" fill="${DIM}"/>`).join('') +
      `<path d="${arrow(at)}" fill="${LIGHT}"/>`)
  }
  if (at === 14) return ps ? svg(28, plate(28) + lines(9, 19)) : svg(24, disc + lines(7.5, 16.5))
  if (ps) return svg(40, plate(40) + `<rect x="7" y="5.5" width="26" height="13" rx="3" fill="none" stroke="${LIGHT}" stroke-width="1.6"/>`)
  return svg(24, disc + `<rect x="6.2" y="7.2" width="8" height="6.2" rx="1" fill="none" stroke="${LIGHT}" stroke-width="1.5"/>` +
    `<rect x="9.8" y="10.6" width="8" height="6.2" rx="1" fill="${DARK}" stroke="${LIGHT}" stroke-width="1.5"/>`)
}

export function padIcons(at: number[], look: PadLook): string {
  return at.map(button => padIcon(button, look)).join('')
}

/** Whether a Gamepad API controller is a PlayStation one: Sony's vendor id, or its name. */
export function isPlayStationPad(pad: Gamepad): boolean {
  return /\b054c\b|dualsense|dualshock|wireless controller|playstation/i.test(pad.id)
}

/** A PlayStation controller as the core sees it, where known. The launcher
 * goes by the Gamepad API alone. */
const hostPlayStation: boolean | null = null

/** How the buttons are drawn, as the prompts in the game choose: the pad used
 * last while it is still connected, else a PlayStation one if connected, else
 * Xbox only when another pad is. With no pad at all they are PlayStation ones. */
export function padLook(pads: readonly (Gamepad | null)[] = gamepads(), host: boolean | null = hostPlayStation): PadLook {
  const live = pads.filter((pad): pad is Gamepad => !!pad?.connected)
  const playstation = host === true || live.some(isPlayStationPad)
  const other = live.some(pad => !isPlayStationPad(pad))
  const last = live.reduce<Gamepad | undefined>((used, pad) => !used || pad.timestamp > used.timestamp ? pad : used, undefined)
  if (last && isPlayStationPad(last) && (playstation || !other)) return 'playstation'
  if (last && !isPlayStationPad(last) && other) return 'xbox'
  return playstation || !other ? 'playstation' : 'xbox'
}

// Only the icons change: focus, scroll and a row listening stay as they are.
function redrawIcons(): void {
  const look = padLook()
  for (const box of document.querySelectorAll<HTMLElement>('[data-pad-icons]')) {
    if (box.dataset.look === look || !box.dataset.padIcons) continue
    box.dataset.look = look
    box.innerHTML = padIcons(box.dataset.padIcons.split(' ').map(Number), look)
  }
}

/** How often the icons follow the pads. */
const STEP = 150
let watching = false

/** Keeps the icons on the controller in use for as long as they are on the page. */
export async function watchPadLook(): Promise<void> {
  if (watching) return
  watching = true
  try {
    while (document.querySelector('[data-pad-icons]')) {
      if (!document.hidden) redrawIcons()
      await new Promise(done => setTimeout(done, STEP))
    }
  } finally {
    watching = false
  }
}

/** The control of an action's row: the buttons that do it, pressed to bind another. */
export function renderRemapControl(key: string, id: string, disabled: boolean): string {
  if (state.capturingRemap === key) {
    return `<span class="kb-capture-box">
      <span class="kb-capture-prompt" role="status">${tx('Press a controller button…')}</span>
      <button type="button" class="btn sm ghost" id="${id}" data-remap-cancel="1">${tx('Cancel')}</button>
    </span>`
  }
  const by = pressingAction(key)
  const look = padLook()
  const shown = by.length ? by.map(at => named(buttons[at][0])).join(', ') : t('None')
  return `<span class="kb-pill">
    <button type="button" class="kb-pill-key pad-pill" id="${id}" data-remap-capture="${esc(key)}"
      title="${tx('Click to rebind ({0})', shown)}"${disabled ? ' disabled' : ''}>
      <span class="pad-icons" data-pad-icons="${by.join(' ')}" data-look="${look}">${by.length ? padIcons(by, look) : esc(shown)}</span>
      ${by.length ? `<span class="pad-names">${esc(shown)}</span>` : ''}
    </button>
  </span>`
}

/** The row of an action, as a key row on the Keyboard & Mouse tab: its name,
 * and the buttons that do it. `key` is its row key, "pad:" and its place in padActions. */
export function renderRemapRow(key: string): string {
  const label = padActionOf(key)?.label ?? key
  const id = 'setting-' + key.replace(':', '-')
  return `
    <div class="setting-row ${remapActionMoved(key) ? 'is-modified' : ''}" data-row-key="${esc(key)}">
      <div class="setting-info">
        <div class="setting-label-row">
          <label class="setting-label" for="${id}">${tx(label)}</label>
          <span class="mod-dot" title="${esc(t('Modified from default'))}"></span>
        </div>
      </div>
      <div class="setting-control-cell">
        <button type="button" class="btn sm icon-only ghost revert-btn" data-revert-kind="remap" data-revert-key="${esc(key)}"
          title="${tx('Reset {0}', t(label))}" aria-label="${tx('Reset {0}', t(label))}">${icons.revert}</button>
        ${renderRemapControl(key, id, false)}
      </div>
    </div>`
}

// The Gamepad API's standard buttons, in the order of remapFields. View is 8
// on an Xbox controller; a DualSense has Create there and its touchpad at 17.
const standard: number[][] = [[0], [1], [2], [3], [4], [5], [6], [7], [10], [11], [12], [13], [14], [15], [9], [8, 17]]
const triggers = [6, 7]
/** How long a row listens for a button. */
const waitMs = 5000

/** Which of remapFields' buttons the controllers hold, by their place there. */
export function heldButtons(pads: readonly (Gamepad | null)[]): Set<number> {
  const held = new Set<number>()
  for (const pad of pads) {
    if (!pad?.connected || pad.mapping !== 'standard') continue
    standard.forEach((ids, at) => {
      const down = ids.some(id => {
        const button = pad.buttons[id]
        return !!button && (triggers.includes(at) ? button.value >= 0.5 : button.pressed)
      })
      if (down) held.add(at)
    })
  }
  return held
}

const gamepads = (): readonly (Gamepad | null)[] => navigator.getGamepads?.() ?? []
let listening = 0

/** The row of `key` waits for the controller button that is to do its action,
 * Circle too. Escape, or nothing pressed in 5 seconds, cancels; a button
 * already down is not the one. */
export function startRemapCapture(key: string): void {
  state.capturingBind = null
  state.capturingRemap = key
  const run = ++listening
  const started = Date.now()
  let ignored: Set<number> | undefined
  const tick = () => {
    if (run !== listening || state.capturingRemap !== key) return
    try {
      const held = heldButtons(gamepads())
      const before = ignored ??= held
      for (const at of before) if (!held.has(at)) before.delete(at)
      const fresh = [...held].filter(at => !before.has(at))
      if (fresh.length) bindRemap(key, fresh[0])
      else if (Date.now() - started < waitMs) setTimeout(tick, 16)
      // One is connected, but which of its buttons is which is not known.
      else if (gamepads().some(pad => pad?.connected && pad.mapping !== 'standard')) failCapture(unreadable)
      else cancelRemapCapture()
    } catch (error) {
      console.warn('Controller capture stopped:', error)
      failCapture(unreadable)
    }
  }
  // WebKitGTK can be built without the Gamepad API.
  if (!navigator.getGamepads) {
    return failCapture('This system does not report controllers to the launcher. Change buttons in the game menu instead.')
  }
  views.drawSettingsTabContent()
  tick()
}

const unreadable = 'The controller could not be read. Change buttons in the game menu instead.'

/** Listening ends without a button, and says why. */
function failCapture(why: string): void {
  cancelRemapCapture()
  setNotice(t(why), true)
}

export function cancelRemapCapture(): void {
  if (state.capturingRemap === null) return
  listening++
  state.capturingRemap = null
  views.drawSettingsTabContent()
}

/** Stages what each button of `set` presses where it changed or `keep` is
 * set. On foot its own is the default; a seat's set writes its own, so as to
 * keep its choices apart. True if anything is to be written. */
function stageTargets(set: RemapSet, now: number[], next: number[], keep = false): boolean {
  let staged = false
  remapFieldsOf(set).forEach((key, at) => {
    if ((!keep && next[at] === now[at]) || !state.definitions.has(key)) return
    if (state.config?.linux && Object.hasOwn(state.config.linux.pins, key)) return
    const value = next[at] === at && set === 'foot' ? 'default' : buttons[next[at]][0]
    if (value === 'default') delete state.values[key]
    else state.values[key] = value
    state.pendingSettingWrites[key] = value
    staged = true
  })
  return staged
}

/** Before the first change, every seat's set does what is chosen on foot.
 * From then on each keeps its own: those with nothing chosen are given what
 * they do now. */
function keepApart(): boolean {
  const foot = remapTargets(settingValue)
  let staged = false
  for (const set of remapSets) {
    if (set !== 'foot' && !ownSet(settingValue, set)) staged = stageTargets(set, foot, foot, true) || staged
  }
  return staged
}

/** Button `at` does `action` (both places in remapFields) in `set`, as a key
 * row takes a key, and as in F10: the buttons that did it take what `at` did,
 * or go back to their own action where `at` already did this one. */
function moveAction(set: RemapSet, action: number, at: number): boolean {
  const now = remapTargets(settingValue, set)
  const before = now[at]
  const next = now.map((press, from) => from !== at && press === action ? (before !== action ? before : from) : press)
  next[at] = action
  return stageTargets(set, now, next)
}

/** Writes what was staged. */
function writeStaged(staged: boolean, flash: string): void {
  if (!staged) return
  state.settingsRequest++
  void flushSettingWrites(flash)
}

/** The action of the row of `key` is on button `at` now, in its sets alone. */
function bindRemap(key: string, at: number): void {
  listening++
  state.capturingRemap = null
  const action = actionOf(key)
  if (action) {
    let staged = keepApart()
    for (const set of setsOf(action)) staged = moveAction(set, action.button, at) || staged
    writeStaged(staged, t('{0}: {1}', t(action.label), named(buttons[at][0])))
  }
  views.drawSettingsTabContent()
}

/** The action of the row of `key` goes back on its own button, in its sets. */
export function resetRemapAction(key: string): void {
  const action = actionOf(key)
  if (!action || !remapActionMoved(key)) return
  let staged = keepApart()
  for (const set of setsOf(action)) staged = moveAction(set, action.button, action.button) || staged
  writeStaged(staged, t('{0}: {1}', t(action.label), t('Default')))
  views.refreshSettingsViewPreservingFocus()
}

/** Every set's buttons are staged back to their own: the seats follow on foot again. */
export function stageRemapReset(): void {
  for (const key of allRemapFields) {
    if (!state.definitions.has(key)) continue
    delete state.values[key]
    state.pendingSettingWrites[key] = 'default'
  }
}

export async function resetRemap(): Promise<void> {
  stageRemapReset()
  const write = flushSettingWrites(t('Buttons reset'))
  views.drawSettingsTabContent()
  await write
}
