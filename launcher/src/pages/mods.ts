import { t } from '../i18n'
import { esc } from '../ui'
import type { ModChecks, ModSource, ModUpdate } from '../mods'
import { setNotice } from '../feedback'
import { renderMods, type ModChange, type ModList } from '../mods'
import { saveConfig } from '../persistence'
import { el, profileEditBlocked, tx } from '../render'
import { state } from '../state'
import { type Page, views } from '../views'
import { invoke } from '@tauri-apps/api/core'
import { open } from '@tauri-apps/plugin-dialog'
import { confirmAction } from '../confirm'
import { flushPendingWrites } from '../flush'
import { t as profileText } from '../i18n'
import type { Config } from '../types'
import type { ModProfiles } from '../mods'

function modsLocked(): boolean {
  return profileEditBlocked()
}

async function refreshMods(): Promise<void> {
  const id = ++state.modsRequest
  const root = state.config.paths.larpExe
  const extra = state.config.paths.modsDir
  try {
    const [next, profiles] = await Promise.all([
      invoke<ModList>('list_mods', { config: state.config }),
      invoke<ModProfiles>('list_mod_profiles').catch(() => null),
    ])
    next.profiles = profiles
    if (id !== state.modsRequest || root !== state.config.paths.larpExe || extra !== state.config.paths.modsDir) return
    state.mods = next
    if (state.tab === 'Mods') views.renderPane()
  } catch (error) {
    if (id === state.modsRequest && state.tab === 'Mods') setNotice(error, true)
  }
}

async function changeMods(action: () => Promise<unknown>, status = ''): Promise<void> {
  if (modsLocked()) { views.renderPane(); return }
  state.modsBusy = true
  if (action !== checkUpdates) checks.clear()
  progress = status
  ++state.modsRequest
  const focusId = document.activeElement?.id
  if (state.tab === 'Mods') views.renderPane()
  try {
    await action()
  } catch (error) {
    setNotice(error, true)
  } finally {
    progress = ''
    state.modsBusy = false
    state.runtimeAuto?.settled()
    await refreshMods()
    if (state.tab === 'Mods' && focusId && document.activeElement === document.body) el(focusId)?.focus({ preventScroll: true })
  }
}

async function setMod(change: ModChange, enabled: boolean): Promise<void> {
  switch (change.kind) {
    case 'native': {
      const previous = state.config.launch.disableNativeMods
      state.config.launch.disableNativeMods = !enabled
      try { await saveConfig('Native mods') }
      catch (error) { state.config.launch.disableNativeMods = previous; throw error }
      break
    }
    case 'file':
      await invoke('toggle_mod', { config: state.config, path: change.path, enabled })
      break
    case 'vise':
      await invoke('toggle_vise', { config: state.config, enabled })
      break
    case 'plugin':
    case 'script':
      await invoke('toggle_vise_item', { config: state.config, kind: change.kind, name: change.name, enabled })
  }
}

type ProfileAction = { kind: 'create' | 'rename' | 'select'; name: string } | { kind: 'delete' | 'restore' }

async function editModProfile(action: ProfileAction): Promise<void> {
  await changeMods(async () => {
    state.editingProfile = true
    views.updateChrome()
    try {
      if (state.pendingPaths?.size && (await Promise.all(state.pendingPaths)).includes(false)) return
      await flushPendingWrites()
      if (state.saveError) throw profileText('Save failed')
      const run = state.configQueue.then(async () => {
        const active = state.mods?.profiles?.active
        if (!active) throw 'profile-missing'
        const next = await invoke<Config>('edit_mod_profile', { config: state.config, action, active })
        // Only the local native flag belongs in config. Preserve newer, unrelated edits.
        state.config.launch.disableNativeMods = next.launch.disableNativeMods
      })
      state.configQueue = run.then(() => undefined, () => undefined)
      await run
      setNotice()
    } catch (error) {
      if (error === 'profile-name') throw profileText('Use a profile name of 1 to 40 characters.')
      if (error === 'profile-duplicate') throw profileText('A profile with that name already exists.')
      if (error === 'profile-missing') throw profileText('Could not open the profile.') + ' ' + profileText('Refresh')
      if (error === 'profile-recovery') throw profileText('A mod profile switch was interrupted. Restore the previous selection.')
      throw profileText('Could not save the profile.') + ' ' + String(error)
    } finally {
      state.editingProfile = false
      views.updateChrome()
    }
  })
}

async function manageProfile(action: string, selected?: string): Promise<void> {
  if (modsLocked()) return
  const active = state.mods?.profiles?.active ?? 'Default'
  if (action === 'mods-restore') return editModProfile({ kind: 'restore' })
  if (action === 'mods-select') {
    if (selected && selected !== active) await editModProfile({ kind: 'select', name: selected })
    return
  }
  if (action === 'mods-delete') {
    if (await confirmAction(profileText('Delete profile'), tx('Delete “{0}” and switch to the Default mod profile?', active),
      profileText('Delete profile')) && active === state.mods?.profiles?.active) await editModProfile({ kind: 'delete' })
    return
  }
  const rename = action === 'mods-rename'
  const prompt = confirmAction(rename ? profileText('Rename profile') : profileText('New profile'),
    `${rename ? '' : `<p>${tx('New profiles start with all mods and loaders off.')}</p>`}
    <input class="input" id="mod-profile-name" maxlength="40" autocomplete="off" dir="auto"
      aria-label="${tx('Profile name')}" placeholder="${tx('Profile name')}">`, profileText('Save profile'))
  const input = el<HTMLInputElement>('mod-profile-name')
  if (!input) return
  if (rename) input.value = active
  input.focus()
  input.select()
  input.onkeydown = event => {
    if (event.key === 'Enter' && !event.isComposing) {
      event.preventDefault()
      input.closest('dialog')?.close('confirm')
    }
  }
  if (await prompt && active === (state.mods?.profiles?.active ?? 'Default')) {
    await editModProfile({ kind: rename ? 'rename' : 'create', name: input.value.trim() })
  }
}

async function chooseModFolder(clear: boolean): Promise<void> {
  const old = state.config.paths.modsDir
  const selected = clear ? '' : await open({ directory: true, multiple: false, defaultPath: old || undefined })
  if (typeof selected !== 'string') return
  state.config.paths.modsDir = selected ? await invoke<string>('check_mods_dir', { config: state.config, path: selected }) : ''
  try { await saveConfig('Extra mods folder') }
  catch (error) { state.config.paths.modsDir = old; throw error }
}

const checks: ModChecks = new Map()
let progress = ''

function renderModsPage(): string {
  return renderMods(state.mods, state.config.paths.modsDir, state.config.launch.disableNativeMods, modsLocked(), { checks, progress })
}

function repositoryDialog(path: string, source?: ModSource | null): Promise<{ repo: string | null; version: string } | undefined> {
  const dialog = document.createElement('dialog')
  dialog.className = 'save-confirm mod-dialog'
  dialog.setAttribute('aria-labelledby', 'mod-dialog-title')
  dialog.innerHTML = `<form method="dialog">
    <h2 id="mod-dialog-title">${esc(t('Link a repository'))}</h2>
    <bdi class="mod-path" dir="ltr">${esc(path)}</bdi>
    <label><bdi>GitHub / Forgejo</bdi>
      <input name="repo" dir="ltr" required maxlength="240" autocomplete="off" autofocus spellcheck="false"
        placeholder="https://github.com/owner/repo" value="${esc(source?.repo ?? '')}"></label>
    <p>${esc(t('Use owner/repo or an HTTPS repository URL on github.com, git.vodka.build or codeberg.org.'))}</p>
    <label>${esc(t('Installed version (optional)'))}
      <input name="version" dir="ltr" maxlength="255" placeholder="v1.0.0" value="${esc(source?.version ?? '')}"></label>
    <p>${esc(t('Links follow file paths. Review the link and version after replacing a file.'))}</p>
    <p>${esc(t('Only use repositories you trust. Leave the version blank if you don’t know it.'))}</p>
    <div class="version-actions">
      <button class="btn sm primary" value="save">${esc(t('Save link'))}</button>
      ${source ? `<button class="btn sm" formnovalidate value="unlink">${esc(t('Unlink'))}</button>` : ''}
      <button class="btn sm" formnovalidate value="cancel">${esc(t('Cancel'))}</button>
    </div></form>`
  document.body.append(dialog)
  return new Promise(resolve => {
    dialog.onclose = () => {
      const data = new FormData(dialog.querySelector('form')!)
      dialog.remove()
      resolve(dialog.returnValue === 'unlink' ? { repo: null, version: '' }
        : dialog.returnValue === 'save' ? { repo: String(data.get('repo')).trim(), version: String(data.get('version') ?? '').trim() }
          : undefined)
    }
    dialog.showModal()
  })
}

async function checkUpdates(): Promise<void> {
  const paths = Object.entries(state.mods?.updates ?? {}).filter(([, source]) => source).map(([path]) => path)
  checks.clear()
  const config = structuredClone(state.config)
  const request = state.modsRequest
  // Keep the number of simultaneous metadata requests bounded. A broken
  // repository must not hide updates from other authors.
  const pending = paths.values()
  async function worker() {
    for (const path of pending) {
      if (request !== state.modsRequest) return
      const source = state.mods?.updates?.[path]
      const result = await invoke<ModUpdate>('check_mod_update', { config, path }).catch(error => String(error))
      if (request !== state.modsRequest) return
      if (source && (typeof result === 'string' ||
        (source.repo === result.source.repo && source.version === result.source.version))) {
        checks.set(path, { source, result })
      }
      progress = `${t('Checking…')} ${checks.size}/${paths.length}`
      if (state.tab === 'Mods') views.renderPane()
    }
  }
  await Promise.all([worker(), worker(), worker()])
}

function wireModKeys(): void {
  for (const row of document.querySelectorAll<HTMLElement>('.mods-page .mod-row')) {
    row.onkeydown = event => {
      if (event.key === 'ArrowLeft' || event.key === 'ArrowRight' || event.key === 'Enter') {
        event.preventDefault()
        row.querySelector('input')?.click()
      } else if (event.key === 'ArrowUp' || event.key === 'ArrowDown') {
        event.preventDefault()
        const controls = [...document.querySelectorAll<HTMLInputElement>('.mods-page [data-mod]:enabled')]
        const index = controls.indexOf(event.target as HTMLInputElement)
        controls[(index + (event.key === 'ArrowUp' ? -1 : 1) + controls.length) % controls.length]?.focus()
      }
    }
  }
}

const modsPage: Page = {
  render: renderModsPage, restoreFocus: true, mounted: wireModKeys,
}

async function runModAction(name: string, triggerBtn?: HTMLButtonElement): Promise<void> {
  const path = triggerBtn?.dataset.path
  switch (name) {
    case 'mods-link': {
      if (!path || modsLocked()) return
      const input = await repositoryDialog(path, state.mods?.updates[path])
      if (input) await changeMods(async () => {
        await invoke('link_mod', { config: state.config, path, ...input })
      }, t('Saving…'))
      break
    }
    case 'mods-check':
      await changeMods(checkUpdates, t('Checking…'))
      break
    case 'mods-refresh':
      checks.clear()
      await refreshMods()
      break
    case 'mods-open':
      await invoke('open_mods_folder', { config: state.config, kind: triggerBtn?.dataset.folder })
      break
    case 'mods-clear':
    case 'mods-browse':
      await changeMods(() => chooseModFolder(name === 'mods-clear'))
      break
    case 'mods-restore':
    case 'mods-new':
    case 'mods-select':
    case 'mods-rename':
    case 'mods-delete':
      await manageProfile(name, triggerBtn?.dataset.name)
      break
  }
}

export { changeMods, modsPage, refreshMods, runModAction, setMod }
