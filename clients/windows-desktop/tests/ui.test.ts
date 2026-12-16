// @vitest-environment jsdom
import { beforeEach, expect, test, vi } from 'vitest'
import { readFileSync } from 'node:fs'

const api = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }))
vi.mock('@tauri-apps/api/core', () => ({ invoke: api.invoke }))
vi.mock('@tauri-apps/api/event', () => ({ listen: api.listen }))

const review = { id: 23, scope: 'Editor', provider: 'ollama:vision', mode: 'background', text: 'hello', disclosure: 'Review first', demo: false }
const view = { revision: 0, status: '', active: false, sharing: false, review: null, replies: [], actions: 0, failed: 0 }
const el = (id: string) => document.getElementById(id) as HTMLInputElement
const update = (payload: object) => api.listen.mock.calls[0][1]({ payload })

beforeEach(async () => {
  vi.resetModules()
  vi.clearAllMocks()
  // jsdom exposes HTMLDialogElement without the native modal methods.
  HTMLDialogElement.prototype.showModal = function () { this.open = true }
  HTMLDialogElement.prototype.close = function () {
    this.open = false
    this.dispatchEvent(new Event('close'))
  }
  document.body.innerHTML = readFileSync('ui/index.html', 'utf-8').split('<body>')[1].split('</body>')[0]
  api.invoke.mockImplementation(async (command, args) => {
    switch (command) {
      case 'initialize': return { settings: { provider: 'ollama', model: 'vision' }, view }
      case 'app_choices': return [{ id: 'opaque', name: 'Editor', pid: 42 }]
      case 'prepare': return { ...review, text: args.text }
      case 'discard_review': return
      case 'start': return { ...view, review, active: true, sharing: true, revision: 1 }
      case 'confirm': return { ...view, review, active: true, sharing: true, revision: 4 }
      case 'key_present': return true
      case 'speech': return args.request.action === 'catalog'
        ? { devices: [{ id: 'mic', name: 'Fixture mic' }], runtime: true, models: [{ id: 'whisper:small', bytes: 1, installed: true }] }
        : { text: 'dictated words' }
      case 'save_settings': return
      default: throw new Error('Unexpected command ' + command)
    }
  })
  await import('../ui/main')
  await vi.waitFor(() => expect(el('target').children).toHaveLength(3))
})

test('consent precedes start and every app refresh invalidates the selected process', async () => {
  expect(api.invoke).not.toHaveBeenCalledWith('start', expect.anything())
  const background = document.querySelector<HTMLInputElement>('[value=background]')!
  expect(background.disabled).toBe(true)
  el('target').value = 'opaque'
  el('target').dispatchEvent(new Event('change'))
  background.click()
  el('text').value = 'hello'
  el('text').dispatchEvent(new Event('input'))
  el('submit').click()
  await vi.waitFor(() => expect(el('review').hasAttribute('open')).toBe(true))
  expect(api.invoke).toHaveBeenCalledWith('prepare', { target: 'opaque', mode: 'background', text: 'hello' })
  expect(api.invoke).not.toHaveBeenCalledWith('start', expect.anything())
  el('cancel').click()
  expect(api.invoke).toHaveBeenCalledWith('discard_review', { review: 23 })
  el('refresh').click()
  await vi.waitFor(() => expect(el('target').value).toBe(''))
  expect(el('submit').disabled).toBe(true)
})

test('renders replies as plain text, rejects stale UI updates and binds approval to both IDs', async () => {
  const active = { ...view, review, active: true, sharing: true, revision: 3, replies: ['<img src=x onerror=bad()>'],
    confirmation: { id: 'specific', summary: 'Click Send', remainingMs: 45000 } }
  update(active)
  update(view)
  expect(el('privacy').textContent).toBe('Sharing one app')
  expect(el('replies').querySelector('img')).toBe(null)
  expect(el('replies').textContent).toContain('<img')
  expect(el('approval').hasAttribute('open')).toBe(true)
  expect(document.activeElement).toBe(el('deny'))
  el('allow').click()
  el('allow').click()
  expect(api.invoke.mock.calls.filter(([name]) => name === 'confirm')).toEqual([['confirm', { run: 23, id: 'specific', approved: true }]])
  await vi.waitFor(() => expect(el('approval').hasAttribute('open')).toBe(false))
  update({ ...view, review, revision: 5 })
  expect(el('privacy').textContent).toBe('Sharing off')
})

test('hosted credentials are never filled from saved state or retained when switching provider', async () => {
  el('settings').click()
  el('vendor').value = 'openai'
  el('vendor').dispatchEvent(new Event('change'))
  await vi.waitFor(() => expect(el('forget').hidden).toBe(false))
  expect(el('key').value).toBe('')
  el('key').value = 'placeholder'
  el('vendor').value = 'ollama'
  el('vendor').dispatchEvent(new Event('change'))
  expect(el('key').value).toBe('')
  expect(el('key-box').hidden).toBe(true)
})

test('dictation returns an editable draft and cannot auto-submit a request', async () => {
  el('text').value = 'Keep this'
  el('voice').click()
  await vi.waitFor(() => expect(el('record').disabled).toBe(false))
  expect(api.invoke).toHaveBeenCalledWith('speech', { request: { action: 'catalog' } })
  expect(api.invoke).not.toHaveBeenCalledWith('speech', { request: expect.objectContaining({ action: 'dictate' }) })
  el('record').click()
  await vi.waitFor(() => expect(el('text').value).toBe('Keep this dictated words'))
  expect(api.invoke).toHaveBeenCalledWith('speech', { request: { action: 'dictate', model: 'whisper:small', device: 'mic' } })
  expect(api.invoke).not.toHaveBeenCalledWith('prepare', expect.anything())
  expect(api.invoke).not.toHaveBeenCalledWith('start', expect.anything())
})
