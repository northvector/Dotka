import { controllerGroups, keybindGroups, neuralRenderingFields, settingsTabs } from '../../controls'
import type { Definition, SettingsTab } from '../../types'

export type Section = { id: SettingsTab; label: string; keys: string[] }

export const parents: Partial<Record<SettingsTab, SettingsTab>> = {
  keybinds: 'controls', buttons: 'controls', experimental: 'advanced', version: 'launcher',
}

export type Group = [string, string[]]
export const groups: Partial<Record<SettingsTab, Group[]>> = {
  graphics: [
    ['Preset', ['preset', 'console']],
    ['Image quality', ['upscaler', 'upscaler_mode', 'upscaler_sharpener', 'upscaler_sharpening', 'ray_reconstruction', 'raw_reflections', 'rrPreset', 'dlssPreset']],
    ['Frame generation', ['frame_generation', 'frame_generator', 'useMfgUnlocker']],
    ['Input delay', ['reflex', 'frame_warp']],
    ['Detail', ['texture_detail', 'texture_sharpness', 'anisotropic_filtering', 'full_reflections', 'draw_scale', 'crowd_density', 'traffic_density']],
    ['Effects', ['motion_blur', 'depth_of_field', 'color_filter', 'vignette', 'aim_vignette', 'dark_edges', 'heat_haze']],
    ['Experimental', neuralRenderingFields],
  ],
  display: [
    ['Screen', ['display_mode', 'gameDisplay', 'aspectRatio', 'resolution', 'ultrawide', 'noLetterbox', 'vsync', 'frame_rate', 'frame_pacing']],
    ['Brightness and HDR', ['gamma', 'hdr', 'hdr_peak_brightness', 'hdr_paper_white', 'hdr_black_level', 'hdr_brightness']],
    ['Overlays', ['perf_overlay', 'panel_scale', 'panel_key', 'perf_alerts', 'menu_key', 'first_person_key', 'hidePipelineBanner']],
  ],
  controls: [
    ['General', ['enabled']],
    ['Mouse', ['nativeAim', 'aimSensitivity', 'sensitivity', 'invertY', 'menuMouse', 'wheelWeaponSwitch']],
    ['Keyboard', ['keybinds', 'prompts', 'nativeActions', 'aircraftBumperYaw', 'aircraftTenkeyless', 'autoPadLayout', 'keyboardDriving', 'vehicleAutoCenter', 'gasRiseMs', 'sprintMode']],
    ['DualSense', ['controller_connection', 'controller_vibration_strength', 'controller_haptics_boost', 'controller_trigger_strength', 'controller_trigger_aim', 'controller_trigger_shoot', 'controller_trigger_brake', 'controller_trigger_gas', 'controller_trigger_stiffness']],
    ['Sound and light', ['controller_speaker', 'controller_speaker_volume', 'controller_mute_button', 'controller_speaker_phone', 'controller_cop_scanner', 'controller_light_bar', 'controller_light_bar_color', 'controller_light_bar_jason', 'controller_light_bar_lucia', 'controller_wanted_stars']],
    ['Touchpad', ['controller_touchpad', 'controller_touchpad_sensitivity', 'controller_touchpad_invert', 'controller_swipe_up', 'controller_swipe_up_hold', 'controller_swipe_down', 'controller_swipe_down_hold', 'controller_swipe_left', 'controller_swipe_left_hold', 'controller_swipe_right', 'controller_swipe_right_hold']],
    ['Controller', ['buttons', 'dsInput', 'dsTriggers', 'dsTriggerStrength', 'dsHaptics', 'dsLightbar', 'left_stick_sensitivity', 'left_stick_curve', 'right_stick_sensitivity', 'right_stick_curve']],
  ],
  buttons: controllerGroups.map(({ label, keys }): Group => [label, keys]),
  game: [
    ['General', ['gameLanguage', 'skipIntro']],
    ['Camera', ['first_person', 'first_person_fov']],
    ['Fixes', ['steadierSound', 'weatherFix', 'rainFix', 'rain_fix']],
    ['Owned content', ['ultimateEdition', 'viceCityPack']],
  ],
  launcher: [
    ['Appearance', ['language', 'uiScale', 'theme', 'palette']],
    ['Behavior', ['autoMinimize', 'autoRuntimes', 'rememberWindowState', 'playtime', 'desktopShortcut', 'version']],
    ['Folders', ['gameDir', 'larpExe', 'dataDir', 'cacheDir', 'bindings']],
  ],
  advanced: [
    ['Rendering', ['dlssInt8', 'radeonRuntime', 'frame_warp_reach', 'scaling_mode', 'taa', 'motion_blur_scale', 'motion_blur_limit']],
    ['Performance', ['asyncCompute', 'subrenderWorkers', 'prepareMode', 'lazyPipelines', 'gpuCrashDiagnostics', 'gpuCrashAuto']],
    ['Memory', ['cardBudget', 'streamBudget', 'keptMipsMb', 'mipBias', 'dstorageCacheGb']],
    ['Presentation', ['allowTearing', 'sync_interval']],
    ['Overrides', ['experimental', 'mfgUnlocker', 'shaderReplace', 'driverProfile']],
  ],
}

export function settingsSections(definitions: Iterable<Definition>, overrides: readonly string[] = []): Section[] {
  const sections = settingsTabs.map(tab => {
    const keys = groups[tab.id]!.flatMap(([, keys]) => keys)
    if (tab.id === 'launcher') keys.push(...overrides.map(id => 'runner-' + id))
    return { ...tab, keys }
  })
  return [...sections,
    { id: 'keybinds', label: 'Key bindings', keys: keybindGroups.flatMap(group => group.actions.map(action => action.key)) },
    { id: 'buttons', label: 'Controller buttons', keys: controllerGroups.flatMap(group => group.keys) },
    { id: 'experimental', label: 'Engine overrides', keys: [...definitions].filter(def => def.advanced).map(def => def.key) },
    { id: 'version', label: 'Version', keys: [] },
  ]
}

// Only When::Start settings must wait for another launch. When::Reset
// settings can also take effect when the game recreates its renderer.
export const startOnly = new Set([
  'resolution', 'hdr', 'depth_of_field', 'vignette', 'aim_vignette', 'dark_edges',
  'heat_haze', 'reflection_quality', 'rt_local_shadows', 'enabled', 'prompts', 'texture_sharpness',
  'anisotropic_filtering', 'full_reflections', 'raw_reflections',
])
