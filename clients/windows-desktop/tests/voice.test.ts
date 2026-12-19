// @vitest-environment jsdom
import { beforeEach, expect, test, vi } from 'vitest'
import { readFileSync } from 'node:fs'
import { wireSpeech } from '../ui/voice'

const api = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }))
vi.mock('@tauri-apps/api/core', () => ({ invoke: api.invoke }))
vi.mock('@tauri-apps/api/event', () => ({ listen: api.listen }))

const el = (id: string) => document.getElementById(id) as HTMLInputElement
const draft = vi.fn()
const model = 'canary:180m-flash'
const defaults = { device: 'saved', model, language: 'fr', hotkey: false, spoken: false }
const listeners = new Map<string, (event: { payload: unknown }) => void>()
const emit = (event: string, payload: unknown) => listeners.get(event)!({ payload })
const progress = (payload: unknown) => emit('speech-progress', payload)
let resolveDraft: (result: { text: string }) => void
let catalog: {
  devices: { id: string; name: string }[]
  runtime: boolean
  models: { id: string; bytes: number; installed: boolean; languages: string[] }[]
}

beforeEach(() => {
  listeners.clear()
  vi.clearAllMocks()
  HTMLDialogElement.prototype.showModal = function () { this.open = true }
  HTMLDialogElement.prototype.close = function () { this.open = false }
  document.body.innerHTML = readFileSync('ui/index.html', 'utf-8').split('<body>')[1].split('</body>')[0]
  el('compose').disabled = false
  catalog = {
    devices: [{ id: 'other', name: 'Default' }, { id: 'saved', name: 'USB' }],
    runtime: true,
    models: [
      { id: 'whisper:small', bytes: 50, installed: true, languages: [] },
      { id: model, bytes: 100, installed: true, languages: ['fr', 'en'] }
    ]
  }
  api.listen.mockImplementation((event, handler) => listeners.set(event, handler))
  api.invoke.mockImplementation(async (cmd, args) => {
    if (cmd === 'preferences') return { saved: defaults }
    if (cmd === 'speech' && args.request.action === 'catalog') return catalog
    if (cmd === 'speech' && args.request.action === 'dictate') return new Promise(resolve => { resolveDraft = resolve })
    if (['end_speech', 'save_preferences', 'silence'].includes(cmd)) return
    throw new Error('unexpected ' + cmd)
  })
})

async function open() {
  await wireSpeech(draft)
  el('voice').click()
  await vi.waitFor(() => expect(el('voice-choices').disabled).toBe(false))
}

test('Space accepts only final text, keeps provisional text inert and never submits', async () => {
  await open()
  expect(el('microphone').value).toBe('saved')
  expect(el('speech-language').value).toBe('fr')
  el('record').dispatchEvent(new KeyboardEvent('keydown', { code: 'Space', repeat: true }))
  expect(api.invoke).toHaveBeenCalledTimes(2)
  el('record').dispatchEvent(new KeyboardEvent('keydown', { code: 'Space' }))
  expect(api.invoke).toHaveBeenLastCalledWith('speech', {
    request: { action: 'dictate', device: 'saved', model, language: 'fr', space: true }
  })
  progress({ phase: 'recording' })
  progress({ partial: '<img src=bad>run now' })
  expect(el('voice-preview').textContent).toBe('Preview · <img src=bad>run now')
  expect(el('voice-preview').querySelector('img')).toBeNull()
  expect(draft).not.toHaveBeenCalled()
  window.dispatchEvent(new KeyboardEvent('keyup', { code: 'Space' }))
  expect(api.invoke).toHaveBeenLastCalledWith('end_speech', { discard: false })
  progress({ phase: 'transcribing' })
  resolveDraft({ text: '  final  ' })
  await vi.waitFor(() => expect(draft).toHaveBeenCalledWith('final'))
  expect(el('voice-preview').textContent).toBe('')
  expect(api.invoke.mock.calls.map(([name]) => name)).toEqual(['preferences', 'speech', 'speech', 'end_speech'])
})

test('releasing Space before startup cancels even if a worker reports ready late', async () => {
  await open()
  el('record').dispatchEvent(new KeyboardEvent('keydown', { code: 'Space' }))
  window.dispatchEvent(new KeyboardEvent('keyup', { code: 'Space' }))
  expect(api.invoke).toHaveBeenLastCalledWith('end_speech', { discard: true })
  progress({ phase: 'starting' })
  progress({ phase: 'recording' })
  expect(el('finish').hidden).toBe(true)
  resolveDraft({ text: 'late' })
  await vi.waitFor(() => expect(el('speech').hasAttribute('open')).toBe(false))
  expect(draft).not.toHaveBeenCalled()
})

test('cancel during startup or decoding rejects late drafts', async () => {
  await open()
  for (const late of [true, false]) {
    el('record').click()
    if (!late) {
      progress({ phase: 'recording' })
      progress({ partial: 'private' })
      progress({ phase: 'transcribing' })
    }
    el('voice-cancel').click()
    if (late) progress({ phase: 'recording' })
    expect(api.invoke).toHaveBeenLastCalledWith('end_speech', { discard: true })
    expect(el('voice-preview').textContent).toBe('')
    resolveDraft({ text: 'ignore' })
    await vi.waitFor(() => expect(el('speech').hasAttribute('open')).toBe(false))
    expect(draft).not.toHaveBeenCalled()
    el('voice').click()
    await vi.waitFor(() => expect(el('record').disabled).toBe(false))
  }
})

test('global holds require saved opt-in, idle composer and no open review', async () => {
  await open()
  el('voice-cancel').click()
  emit('push-to-talk', 1)
  expect(el('speech').hasAttribute('open')).toBe(false)
  el('voice').click()
  await vi.waitFor(() => expect(el('record').disabled).toBe(false))
  el('voice-hotkey').click()
  el('spoken').click()
  el('save-voice').click()
  await vi.waitFor(() => expect(el('voice-status').textContent).toContain('saved'))
  expect(api.invoke).toHaveBeenCalledWith('save_preferences', { prefs: { ...defaults, hotkey: true, spoken: true } })
  el('voice-cancel').click()
  el('compose').disabled = true
  emit('push-to-talk', 2)
  el('compose').disabled = false
  el('review').setAttribute('open', '')
  emit('push-to-talk', 3)
  el('review').removeAttribute('open')
  emit('push-to-talk', 4)
  emit('push-to-talk', 5)
  const dictation = api.invoke.mock.calls.filter(([, args]) => args?.request?.action === 'dictate')
  expect(dictation).toEqual([['speech', { request: { action: 'dictate', device: 'saved', model, language: 'fr', press: 4 } }]])
  resolveDraft({ text: 'review this' })
  await vi.waitFor(() => expect(draft).toHaveBeenCalledWith('review this'))
})

test('missing saved device never silently switches to the new default', async () => {
  catalog.devices.pop()
  await open()
  expect(el('record').disabled).toBe(true)
  expect(el('microphone').value).toBe('')
  el('voice-hotkey').click()
  el('save-voice').click()
  expect(el('voice-error').textContent).toContain('connected microphone')
  catalog.devices.push({ id: 'saved', name: 'USB' })
  el('scan').click()
  await vi.waitFor(() => expect(el('microphone').value).toBe('saved'))
  expect(el('record').disabled).toBe(false)
  el('speech-model').value = 'whisper:small'
  el('speech-model').dispatchEvent(new Event('change'))
  expect(el('speech-language').disabled).toBe(true)
  expect(el('speech-language').value).toBe('')
})

test('catalog failure disables stale devices while retaining saved input preferences', async () => {
  await open()
  api.invoke.mockRejectedValueOnce('Python unavailable')
  el('scan').click()
  await vi.waitFor(() => expect(el('voice-error').textContent).toContain('Python unavailable'))
  expect(el('record').disabled).toBe(true)
  expect(el('microphone').value).toBe('')
  el('spoken').click()
  el('save-voice').click()
  expect(api.invoke).toHaveBeenLastCalledWith('save_preferences', { prefs: { ...defaults, spoken: true } })
})

test('install requires a click, reports progress and does not trust a failed download', async () => {
  catalog.models[1].installed = false
  await open()
  expect(api.invoke.mock.calls.map(([, args]) => args?.request?.action)).toEqual([undefined, 'catalog'])
  expect(el('model-status').textContent).toContain('Hugging Face')
  api.invoke.mockRejectedValueOnce('Model failed verification')
  el('install').click()
  progress({ progress: 78 })
  expect((el('download-progress') as unknown as HTMLProgressElement).value).toBe(78)
  expect(api.invoke).toHaveBeenLastCalledWith('speech', { request: { action: 'install', model } })
  await vi.waitFor(() => expect(el('voice-error').textContent).toBe('Model failed verification'))
  expect(el('record').disabled).toBe(true)
  expect(el('install').hidden).toBe(false)
})

test('missing runtime blocks downloads and dictation while local playback remains available', async () => {
  catalog.runtime = false
  catalog.models[1].installed = false
  await open()
  expect(el('install').hidden).toBe(true)
  expect(el('record').disabled).toBe(true)
  expect(el('voice-status').textContent).toContain('local-stt')
  expect(el('spoken').disabled).toBe(false)
  el('voice-cancel').click()
  emit('playback', 'speaking')
  el('silence').click()
  expect(api.invoke).toHaveBeenLastCalledWith('silence')
  emit('playback', 'idle')
  expect(el('silence').hidden).toBe(true)
  emit('playback', 'No Windows voice')
  expect(el('playback-error').textContent).toBe('No Windows voice')
})

test('Codex dictation discloses upload and works without local speech weights', async () => {
  catalog.runtime = false
  await open()
  el('speech-model').value = 'codex:dictation'
  el('speech-model').dispatchEvent(new Event('change'))
  expect(el('model-status').textContent).toContain('OpenAI receives')
  expect(el('install').hidden).toBe(true)
  expect(el('uninstall').hidden).toBe(true)
  expect(el('record').disabled).toBe(false)
  el('record').click()
  expect(api.invoke).toHaveBeenCalledWith('speech', {request:{action:'dictate',model:'codex:dictation',device:'saved'}})
  progress({ phase: 'transcribing' })
  expect(el('voice-status').textContent).toContain('OpenAI')
  resolveDraft({text:'Open OBS'})
  await vi.waitFor(() => expect(draft).toHaveBeenCalledWith('Open OBS'))
})
