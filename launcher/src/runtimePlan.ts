import type { Hardware, Package } from './types'

export function vendor(gpu?: Hardware): 'nvidia' | 'amd' | 'intel' | 'unknown' {
  switch (gpu?.vendorId) {
    case 0x10de: return 'nvidia'
    case 0x1002: return 'amd'
    case 0x8086: return 'intel'
  }
  const name = gpu?.gpu ?? ''
  if (/nvidia|geforce|rtx|gtx/i.test(name)) return 'nvidia'
  if (/amd|radeon/i.test(name)) return 'amd'
  if (/intel|\barc\b/i.test(name)) return 'intel'
  return 'unknown'
}

/** DLSS runs on this Radeon. */
export function radeonDlss(gpu?: Hardware): boolean {
  return !!gpu?.radeonDlss && vendor(gpu) === 'amd'
}

/** The launcher's own runtimes run it. A NeuralHub install is kept until the player chooses these.
 * Keep in step with picks_built_in in ngx_amd.rs. */
export function builtInDlss(gpu: Hardware | undefined, runtime = 'auto'): boolean {
  return radeonDlss(gpu) && (!gpu?.neuralhub || runtime === 'built-in')
}

/** What answers the saved choices on this GPU. Auto is DLSS on NVIDIA and FSR elsewhere.
 * On Radeon, DLSS upscaling and frame generation load together, and only when one was chosen.
 * Keep in step with chosen_at_start in dlss.rs. */
export function providers(gpu: Hardware | undefined, upscaler: string, generator: string, generation: string) {
  const nvidia = vendor(gpu) === 'nvidia'
  const frames = !['default', 'off'].includes(generation) && generator === 'dlss'
  const radeon = radeonDlss(gpu) && upscaler !== 'off' && (upscaler === 'dlss' || frames)
  const automatic = nvidia || radeon ? 'dlss' : 'fsr'
  const resolve = (value: string) => value === 'default' || value === 'dlss' ? automatic : value
  return { upscaler: radeon ? 'dlss' : resolve(upscaler), generator: resolve(generator) }
}

// The provider describes which DLSS stack the selection needs, even before installation.
export function frameGenProvider(arch: string | undefined, int8: boolean, multiplier: string,
  generator = 'dlss'): 'native' | 'unlocker' | 'int8' | 'none' {
  if (!['default', 'dlss'].includes(generator) || !['2x', '3x', '4x'].includes(multiplier)) return 'none'
  switch (arch) {
    case 'blackwell': case 'rtx50': return 'native'
    case 'ada': case 'rtx40': return multiplier === '2x' ? 'native' : 'unlocker'
    case 'ampere': case 'rtx30':
    case 'turing': case 'rtx20': return int8 ? 'int8' : 'unlocker'
    default: return 'none'
  }
}

// Match dlss_fg_runtime. The INT8 proxy also supports upscaling, while the
// unlocker only loads for active DLSS frame generation.
export function launchHook(arch: string | undefined, int8: boolean, multiplier: string,
  generator = 'dlss'): 'unlocker' | 'int8' | 'none' {
  if (generator === 'xemfg') return 'none' // The dedicated XeMFG startup owns its DLL.
  const provider = frameGenProvider(arch, int8, multiplier, generator)
  if (provider === 'unlocker' || provider === 'int8') return provider
  const xess = generator === 'xess' && ['2x', '3x', '4x'].includes(multiplier)
  if (xess || !['ampere', 'rtx30', 'turing', 'rtx20'].includes(arch ?? '')) return 'none'
  return int8 ? 'int8' : 'none'
}

export function warnNeuralRendering(neuralRendering: boolean, provider: ReturnType<typeof frameGenProvider>,
  multiplier: string, unlocker: boolean): boolean {
  if (!neuralRendering || provider !== 'unlocker') return false
  return unlocker || multiplier === '3x' || multiplier === '4x'
}

interface Selection {
  upscaler: string
  generator: string
  generation: string
  rr: string
  int8: boolean
  unlocker: boolean
  /** The player points to an unlocker DLL of their own. */
  customUnlocker?: boolean
  frameWarp?: string
  radeonRuntime?: string
}

export function runtimePlan(packages: Package[], gpu: Hardware | undefined, selected: Selection, agility = true) {
  if (!agility) packages = packages.filter(pkg => pkg.id !== 'agility')
  const target = vendor(gpu)
  const rtx = target === 'nvidia'
  const { upscaler: up, generator: fg } = providers(gpu, selected.upscaler, selected.generator, selected.generation)
  const wanted = new Set(agility ? ['agility', 'sdl'] : ['sdl'])
  if (up !== 'off') wanted.add(up)
  if (up === 'dlss') {
    if (builtInDlss(gpu, selected.radeonRuntime)) wanted.add('opennr')
    if (selected.rr === 'on') wanted.add('dlss-rr')
    if (selected.int8 && selected.generator !== 'xemfg') wanted.add('dlss-int8')
  }
  const fgActive = !['default', 'off'].includes(selected.generation)
  // A saved Frame Warp preference survives switching to an incompatible generator or disabling upscaling.
  if (rtx && selected.frameWarp === 'on' && up !== 'off' && (!fgActive || fg === 'dlss')) {
    wanted.add('dlss-latewarp')
  }
  if (fgActive) {
    // Streamline includes the DLSS frame generator independently of the upscaler.
    if (fg === 'xemfg') {
      wanted.add('xess')
      if (!selected.customUnlocker) wanted.add('mfg')
    } else wanted.add(fg === 'dlss' ? 'streamline' : fg)
  }
  const hook = rtx
    ? launchHook(gpu?.arch, selected.int8, selected.generation, fg) : 'none'
  if (hook === 'int8') wanted.add('streamline').add('dlss-int8')
  if (hook === 'unlocker' && selected.unlocker) {
    wanted.add('streamline')
    if (!selected.customUnlocker) wanted.add('mfg')
  }
  const recommended = packages.filter(pkg => wanted.has(pkg.id))
  const optional = packages.filter(pkg => !wanted.has(pkg.id))
  const pending = recommended.filter(pkg => pkg.status !== 'Verified')
  return { recommended, optional, pending, verified: recommended.length - pending.length }
}
