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
      case 'prepare': return { ...review, text: args.text, mode: args.mode, demo: args.target === 'demo' }
      case 'discard_review': return
      case 'start': return { ...view, review, active: true, sharing: true, revision: 1 }
      case 'confirm': return { ...view, review, active: true, sharing: true, revision: 4 }
      case 'key_present': return true
      case 'speech': return args.request.action === 'catalog'
        ? { devices: [{ id: 'mic', name: 'Fixture mic' }], runtime: true, models: [{ id: 'whisper:small', bytes: 1, installed: true }] }
        : { text: 'dictated words' }
      case 'save_settings': return
      case 'preferences': return { saved: { device: '', model: '', language: '', spoken: false, hotkey: false } }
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

function select(id: string, value: string) {
  el(id).value = value
  el(id).dispatchEvent(new Event('change'))
}

const libraryButton = (text: string) =>
  [...el('library-items').querySelectorAll('button')].find(button => button.textContent === text)!
const tab = (page: string) => document.querySelector<HTMLButtonElement>('[data-page=' + page + ']')!
const routine = {
  name: 'Weekly', plan: { request: 'Search for reports', target: 'Editor', steps: [{ action: 'press', role: 'button', label: 'Search' }] }
}

test('Drive is unavailable in demo and requires a new unchecked permission at each review', async () => {
  const drive = document.querySelector<HTMLInputElement>('[value=drive]')!
  expect(drive.disabled).toBe(true)
  select('target', 'opaque')
  drive.click()
  el('example').click()
  for (let attempt = 0; attempt < 2; attempt++) {
    el('submit').click()
    await vi.waitFor(() => expect(el('review').hasAttribute('open')).toBe(true))
    expect(el('drive-consent').checked).toBe(false)
    expect(el('start').disabled).toBe(true)
    expect(document.activeElement).toBe(el('cancel'))
    el('drive-consent').click()
    expect(el('start').disabled).toBe(false)
    if (!attempt) el('cancel').click()
  }
  expect(api.invoke).not.toHaveBeenCalledWith('start', expect.anything())
  el('start').click()
  expect(api.invoke).toHaveBeenCalledWith('start', { review: 23, drive: true })
})

test('history is opt-in, disabling it revokes recent sharing and the plan option never requests a key', async () => {
  el('settings').click()
  expect(el('history-on').checked).toBe(false)
  expect(el('recent-on').disabled).toBe(true)
  el('history-on').click()
  el('recent-on').click()
  expect(el('recent-on').checked).toBe(true)
  el('history-on').click()
  expect(el('recent-on').checked).toBe(false)
  expect(el('recent-on').disabled).toBe(true)
  select('vendor', 'chatgpt')
  expect(el('model').value).toBe('default')
  expect(el('key-box').hidden).toBe(true)
  expect(api.invoke).not.toHaveBeenCalledWith('key_present', expect.anything())
  api.invoke.mockRejectedValueOnce('Sign in to Codex with ChatGPT.')
  el('check-plan').click()
  await vi.waitFor(() => expect(el('settings-error').textContent).toContain('Sign in'))
  expect(api.invoke).toHaveBeenCalledWith('library', { request: { action: 'checkPlan' } })
  api.invoke.mockRejectedValueOnce('No trusted installation.')
  el('save').click()
  await vi.waitFor(() => expect(el('settings-error').textContent).toContain('No trusted'))
  expect(el('preferences').hasAttribute('open')).toBe(true)
})

test('model discovery explicitly fetches IDs without sending the credential', async () => {
  el('settings').click()
  select('vendor', 'vercel')
  await vi.waitFor(() => expect(el('forget').hidden).toBe(false))
  el('key').value = 'sample'
  api.invoke.mockResolvedValueOnce(['vendor/vision'])
  el('load-models').click()
  await vi.waitFor(() => expect(el('model-list').children).toHaveLength(1))
  expect(api.invoke).toHaveBeenCalledWith('library', { request: { action: 'models', provider: 'vercel' } })
  select('vendor', 'ollama')
  expect(el('model-list').children).toHaveLength(0)
  expect(el('key').value).toBe('')
})

test('history loads only on demand, renders untrusted text safely and reuse creates a draft', async () => {
  expect(api.invoke).not.toHaveBeenCalledWith('library', expect.anything())
  const entry = { id: 7, text: '<img src=bad>', mode: 'drive', scope: 'Editor', status: 'Stopped', created: 123, failed: 0, demo: false }
  api.invoke.mockResolvedValueOnce([entry])
  el('library').click()
  await vi.waitFor(() => expect(libraryButton('Use as draft')).toBeDefined())
  expect(el('library-items').querySelector('img')).toBeNull()
  libraryButton('Delete').click()
  expect(document.activeElement).toBe(el('keep'))
  el('keep').click()
  expect(api.invoke).not.toHaveBeenCalledWith('library', { request: { action: 'deleteHistory', id: 7 } })
  libraryButton('Use as draft').click()
  expect(el('text').value).toBe(entry.text)
  expect(el('target').value).toBe('')
  expect(document.querySelector<HTMLInputElement>('[value="dry-run"]')!.checked).toBe(true)
  expect(api.invoke).not.toHaveBeenCalledWith('prepare', expect.anything())
})

test('routine save uses the completed run, edits the goal, and replay always reviews the bound app', async () => {
  update({ ...view, revision: 2, review, status: 'Completed', candidate: routine.plan })
  el('save-routine').click()
  expect(el('routine-goal').readOnly).toBe(true)
  el('routine-name').value = routine.name
  api.invoke.mockResolvedValueOnce([routine])
  el('routine-submit').click()
  await vi.waitFor(() => expect(libraryButton('Edit')).toBeDefined())
  expect(api.invoke).toHaveBeenCalledWith('library', { request: { action: 'saveRoutine', run: 23, name: 'Weekly' } })
  libraryButton('Edit').click()
  expect(el('routine-goal').readOnly).toBe(false)
  el('routine-goal').value = 'Search for charts'
  api.invoke.mockRejectedValueOnce('Could not update.')
  el('routine-submit').click()
  await vi.waitFor(() => expect(el('routine-error').textContent).toContain('Could not update'))
  expect(el('routine-edit').hasAttribute('open')).toBe(true)
  el('routine-cancel').click()
  expect(libraryButton('Review routine').disabled).toBe(true)
  const app = el('library-items').querySelector('select')!
  app.value = 'opaque'
  app.dispatchEvent(new Event('change'))
  api.invoke.mockResolvedValueOnce({ ...review, routine, text: 'Run Weekly', mode: 'dry-run' })
  libraryButton('Review routine').click()
  await vi.waitFor(() => expect(el('review').hasAttribute('open')).toBe(true))
  expect(el('review-steps').textContent).toContain('Press Search')
  expect(api.invoke).toHaveBeenCalledWith('prepare_routine', { name: 'Weekly', target: 'opaque', mode: 'dry-run' })
  expect(api.invoke).not.toHaveBeenCalledWith('start', expect.anything())
})

test('app notes and preferences surface storage errors and deletion needs confirmation', async () => {
  select('target', 'opaque')
  api.invoke.mockResolvedValueOnce([])
  el('library').click()
  await vi.waitFor(() => expect(tab('notes').disabled).toBe(false))
  api.invoke.mockResolvedValueOnce({})
  tab('notes').click()
  await vi.waitFor(() => expect(el('library-content').disabled).toBe(false))
  expect(el('note-app').value).toBe('Editor')
  el('note-line').value = 'Use outline view'
  api.invoke.mockRejectedValueOnce('Permission denied')
  el('note-form').querySelector('button')!.click()
  await vi.waitFor(() => expect(el('library-error').textContent).toContain('Permission denied'))
  expect(el('note-line').value).toBe('Use outline view')
  api.invoke.mockResolvedValueOnce('Use short replies')
  tab('memory').click()
  await vi.waitFor(() => expect(el('memory-text').value).toBe('Use short replies'))
  el('library-clear').click()
  expect(el('remove').hasAttribute('open')).toBe(true)
  api.invoke.mockResolvedValueOnce('')
  el('erase').click()
  await vi.waitFor(() => expect(el('memory-text').value).toBe(''))
  expect(api.invoke).toHaveBeenCalledWith('library', { request: { action: 'saveMemory', text: '' } })
})

test('opening a known local app requires an explicit click and a new selection before sharing', async () => {
  select('target', 'opaque')
  el('open-local').click()
  expect(api.invoke).not.toHaveBeenCalledWith('open_local', expect.anything())
  select('launch-choice', 'Documents')
  api.invoke.mockRejectedValueOnce('Folder unavailable')
  el('launch').click()
  await vi.waitFor(() => expect(el('launch-error').textContent).toBe('Folder unavailable'))
  expect(el('launcher').hasAttribute('open')).toBe(true)
  api.invoke.mockResolvedValueOnce(undefined)
  el('launch').click()
  await vi.waitFor(() => expect(el('target').value).toBe(''))
  expect(api.invoke).toHaveBeenCalledWith('open_local', { name: 'Documents' })
  expect(el('submit').disabled).toBe(true)
  expect(api.invoke).not.toHaveBeenCalledWith('start', expect.anything())
})

test('guide drawing controls are bound to the current run and hidden in Drive', async () => {
  const guide = { ...view, active:true, sharing:true, revision:1, review:{ ...review, mode:'guide' } }
  update(guide)
  expect(el('marks').hidden).toBe(false)
  api.invoke.mockResolvedValueOnce({ ...guide, paused:true, revision:2 })
  el('toggle-marks').click()
  expect(api.invoke).toHaveBeenCalledWith('drawings', { run: 23, paused: true })
  await vi.waitFor(() => expect(el('toggle-marks').textContent).toBe('Resume drawings'))
  update({ ...guide, revision:3, review:{...review,mode:'drive'} })
  expect(el('marks').hidden).toBe(true)
  expect(el('privacy').textContent).toContain('Drive')
})

test('quick start only opens review and leaves sample offline', async () => {
  select('target', 'opaque')
  el('help').click()
  el('intro-demo').click()
  await vi.waitFor(() => expect(el('review').hasAttribute('open')).toBe(true))
  expect(api.invoke).toHaveBeenCalledWith('prepare', { target:'demo', mode:'dry-run', text:'Show me a sample dry run.' })
  expect(el('start').textContent).toBe('Run sample')
  expect(api.invoke).not.toHaveBeenCalledWith('start',expect.anything())
})

test('saved context switches are independent, survive reopening and stay visible in Library', async () => {
  el('settings').click()
  el('history-on').click()
  el('memory-on').click()
  el('companion').click()
  el('save').click()
  await vi.waitFor(() => expect(el('preferences').hasAttribute('open')).toBe(false))
  expect(api.invoke).toHaveBeenCalledWith('save_settings', {
    settings: { provider:'ollama', model:'vision', companion:true, privacy:{ history:true, memory:true, recent:false, notes:false } },
    key:'',
  })
  el('settings').click()
  expect(el('history-on').checked && el('memory-on').checked).toBe(true)
  expect(el('notes-on').checked || el('recent-on').checked).toBe(false)
  el('dismiss').click()
  api.invoke.mockResolvedValueOnce([])
  el('library').click()
  await vi.waitFor(() => expect(el('library-hint').textContent).toContain('History is on'))
  await vi.waitFor(() => expect(tab('memory').disabled).toBe(false))
  api.invoke.mockResolvedValueOnce('Keep replies short')
  tab('memory').click()
  await vi.waitFor(() => expect(el('memory-text').value).toBe('Keep replies short'))
  expect(el('library-hint').textContent).toContain('Sharing is on')
  el('library-close').click()
  expect(el('memory-text').value).toBe('')
})
