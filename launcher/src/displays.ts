import { t } from './i18n'
import { state } from './state'
import type { GameDisplay } from './types'
import { views } from './views'
import { invoke } from '@tauri-apps/api/core'

type GameDisplays = { displays: GameDisplay[]; width: number | null; height: number | null }

let request = 0

// The number tells two monitors of the same model apart.
function displayLabel({ number, name, width, height }: GameDisplay): string {
  return (name ? `${number}: ${name}` : t('Display {0}', number)) + ` (${width}×${height})`
}

/** The connected display `launch.gameDisplay` names, by either of its ids. */
function chosenDisplay(): GameDisplay | undefined {
  const id = state.config.launch.gameDisplay?.toLowerCase()
  return state.displays?.find(display => display.id.toLowerCase() === id || display.device.toLowerCase() === id)
}

/** Values and labels of the Game display list. A disconnected choice stays in it. */
function gameDisplayOptions(): [string, string][] {
  const { gameDisplay, gameDisplayName } = state.config.launch
  const chosen = chosenDisplay()
  const options: [string, string][] = [['last', t('Last used')], ['primary', t('Primary display')]]
  for (const display of state.displays ?? []) {
    options.push([display === chosen ? gameDisplay : display.id, displayLabel(display)])
  }
  if (gameDisplay && !options.some(([value]) => value === gameDisplay)) {
    const name = gameDisplayName || t('Unknown display')
    options.push([gameDisplay, state.displays ? t('{0} (disconnected)', name) : name])
  }
  return options
}

/** Lists the displays again and takes the size of the one the game opens on for Auto resolution. */
async function refreshDisplays(): Promise<void> {
  if (state.config.linux) return
  const current = ++request
  const { launch, paths } = state.config
  const found = await invoke<GameDisplays>('game_displays', { choice: launch.gameDisplay, dataDir: paths.dataDir })
    .catch(() => undefined)
  if (!found || current !== request) return
  const shown = () => JSON.stringify([state.displays, state.hardware?.displayWidth, state.hardware?.displayHeight])
  const before = shown()
  state.displays = found.displays
  if (state.hardware) {
    state.hardware.displayWidth = found.width ?? undefined
    state.hardware.displayHeight = found.height ?? undefined
  }
  if (shown() !== before && !state.hardwarePending) views.refreshSettingsViewPreservingFocus()
}

export { chosenDisplay, gameDisplayOptions, refreshDisplays }
