import { readdirSync, readFileSync } from 'node:fs'
import ts from 'typescript'
import { builtInDlss, providers, radeonDlss } from '../src/runtimePlan.ts'

// Keep each node attached to its own source file for getText() and parent traversal.
const root = new URL('../src/', import.meta.url)
export const modules = readdirSync(root, { recursive: true })
  .map(path => path.replaceAll('\\', '/'))
  .filter(path => path.endsWith('.ts') && !path.startsWith('locales/'))
  .sort()
  .map(path => ts.createSourceFile(path, readFileSync(new URL(path, root), 'utf8'), ts.ScriptTarget.Latest, true))
export const statements = modules.flatMap(file => [...file.statements])

// What render.ts says of DLSS, for fixtures that leave these functions out and mock the GPU.
export function withDlss(app) {
  const gpu = () => app.isNvidiaGpu?.() ? { vendorId: 0x10de } : app.hardware
  return Object.assign(app, {
    providers, radeonDlss,
    selectedBuiltInDlss: () => builtInDlss(app.hardware, app.config?.launch?.radeonRuntime),
    isDlssGpu: () => !!app.isNvidiaGpu?.() || radeonDlss(app.hardware),
    activeProviders: (generation = app.settingValue('frame_generation'), generator = app.settingValue('frame_generator')) =>
      providers(gpu(), app.settingValue('upscaler'), generator, generation),
  })
}

// The VM fixtures supply both mutable state and redraw callbacks on their global object.
export function launcherScript(source) {
  return ts.transpileModule('const state = globalThis, views = globalThis\n' + source, {
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.None },
  }).outputText
}
