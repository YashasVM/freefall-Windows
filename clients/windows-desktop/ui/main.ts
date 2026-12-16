import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { createIcons, AppWindow, ArrowRight, BookOpen, CircleHelp, Layers, Mic, MousePointer2, RefreshCw, RotateCcw, ScanEye, Settings2, ShieldCheck, Signpost, Square, X } from 'lucide'
import { wireSpeech } from './voice'
import { service, steps, wireLibrary, type Plan, type Privacy, type Routine } from './library'

type Mode = 'dry-run' | 'guide' | 'background' | 'drive'
type Vendor = 'fake' | 'ollama' | 'lmstudio' | 'vllm' | 'openai' | 'anthropic' | 'gemini' | 'openrouter' | 'vercel' | 'chatgpt'
interface Settings { provider: Vendor; model: string; privacy: Privacy; companion: boolean }
interface Choice { id: string; name: string; pid: number }
interface Review { id: number; scope: string; provider: string; mode: Mode; text: string; disclosure: string; demo: boolean; routine?: Routine }
interface Confirmation { id: string; summary: string; remainingMs: number }
interface View {
  revision: number; active: boolean; sharing: boolean; review: Review | null; status: string
  replies: string[]; actions: number; failed: number; error: string | null; confirmation: Confirmation | null
  warning?: string; candidate?: Plan; paused?: boolean
}
interface Initial { settings: Settings; view: View; warning: string | null }

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T
const text = (id: string, value: string) => { $(id).textContent = value }
const show = (id: string, visible: boolean) => { $(id).hidden = !visible }
const button = (id: string) => $<HTMLButtonElement>(id)
const input = (id: string) => $<HTMLInputElement>(id)
const dialog = (id: string) => $<HTMLDialogElement>(id)
const target = $<HTMLSelectElement>('target')
const vendor = $<HTMLSelectElement>('vendor')
const editor = $<HTMLTextAreaElement>('text')
const compose = $<HTMLFieldSetElement>('compose')
const modes = [...document.querySelectorAll<HTMLInputElement>('[name="mode"]')]
const modeLabel = { 'dry-run': 'Dry run', guide: 'Guide', background: 'Background', drive: 'Drive' }
const local = { ollama: 11434, lmstudio: 1234, vllm: 8000 }
const demoRequest = 'Show me a sample dry run.'
let settings: Settings = { provider: 'fake', model: 'demo', companion: false,
  privacy: { history: false, memory: false, recent: false, notes: false } }
let apps: Choice[] = []
let view: View | undefined
let review: Review | undefined
let refreshing = false
let preparing = false
let saving = false
let approvalTimer: number | undefined
let approvalKey = ''
let keyCheck = 0

function notice(error: unknown = '', id = 'alert') {
  text(id, String(error))
  show(id, !!error)
  if (error && $(id).getAttribute('role') === 'alert') $(id).scrollIntoView?.({ block: 'nearest' })
}

function context(review: Review) {
  return [review.scope, modeLabel[review.mode], review.provider].join('   /   ')
}

function configure() {
  const demo = target.value === 'demo'
  const scripted = demo || settings.provider === 'fake'
  for (const mode of modes) mode.disabled = scripted && mode.value !== 'dry-run'
  if (scripted) modes[0].checked = true
  text('scope-note', demo ? 'Offline sample • No screen capture or input. Choose an app to use your model.'
    : scripted ? 'The demo script can preview this app. Choose a model in Settings for Guide, Background or Drive.'
    : 'Only windows of this process on one display are shared, including accessibility text.')
  text('provider', demo ? 'Offline demo' : settings.provider + ' · ' + settings.model)
  editor.placeholder = demo ? demoRequest : 'For example, show me where to change the font size.'
  button('submit').disabled = preparing || refreshing || !target.value || (!demo && !editor.value.trim())
}

async function refresh(reset = false) {
  if (refreshing || view?.active) return
  refreshing = true
  button('refresh').disabled = true
  configure()
  try {
    const choices = await invoke<Choice[]>('app_choices')
    apps = choices
    const wasDemo = !reset && target.value === 'demo'
    target.replaceChildren(new Option('Sample workspace', 'demo'))
    const empty = new Option('Select a visible app', '')
    empty.disabled = true
    target.add(empty)
    for (const app of choices) target.add(new Option(app.name + '  ·  PID ' + app.pid, app.id))
    // A refresh invalidates all opaque picker IDs, even if a PID is reused.
    target.value = wasDemo ? 'demo' : ''
    if (!choices.length) notice('No visible apps found. Open an app and refresh, or try the sample.')
  } catch (error) { notice(error) }
  finally {
    refreshing = false
    button('refresh').disabled = false
    configure()
  }
}

function approval(next: View) {
  const c = next.confirmation
  const key = c && next.review ? next.review.id + '/' + c.id : ''
  if (key === approvalKey) return
  approvalKey = key
  window.clearInterval(approvalTimer)
  if (!c || !next.review) {
    if (dialog('approval').open) dialog('approval').close()
    text('summary', '')
    text('approval-context', '')
    return
  }
  text('summary', c.summary)
  show('resume-drive', next.review.mode === 'drive')
  text('approval-context', context(next.review))
  const until = performance.now() + c.remainingMs
  const tick = () => {
    const remaining = Math.max(0, Math.ceil((until - performance.now()) / 1000))
    text('expires', remaining ? 'Denied automatically in ' + remaining + ' s' : 'Expired. This action cannot be approved.')
    if (!remaining) {
      button('allow').disabled = true
      window.clearInterval(approvalTimer)
    }
  }
  button('deny').disabled = button('allow').disabled = false
  approvalTimer = window.setInterval(tick, 250)
  tick()
  if (!dialog('approval').open) dialog('approval').showModal()
  button('deny').focus()
}

function render(next: View) {
  if (view && next.revision <= view.revision) return
  const starting = next.active && !view?.active
  view = next
  compose.disabled = next.active
  button('settings').disabled = next.active
  button('help').disabled = button('library').disabled = next.active
  show('welcome', !next.review)
  show('activity', !!next.review)
  show('stop', next.active)
  show('clear', !next.active)
  show('retry', !!next.review && !next.active)
  show('save-routine', !next.active && next.status === 'Completed' && !!next.candidate && !next.failed)
  show('marks', next.sharing && next.review?.mode !== 'drive')
  text('toggle-marks', next.paused ? 'Resume drawings' : 'Pause drawings')
  text('privacy', next.sharing ? next.review?.mode === 'drive' ? 'Drive · sharing one app' : 'Sharing one app' : 'Sharing off')
  $('sharing').classList.toggle('live', !!next.sharing)
  text('context', next.review ? context(next.review) : '')
  text('status', next.status)
  text('question', next.review?.text ?? '')
  const replies = $('replies')
  if (starting || !next.review || next.replies.length < replies.children.length) replies.replaceChildren()
  next.replies.forEach((message, i) => {
    const p = replies.children.item(i) ?? replies.appendChild(document.createElement('p'))
    if (p.textContent !== message) p.textContent = message
  })
  notice(next.error ?? '', 'error')
  notice(next.warning ?? '', 'task-warning')
  const result = next.review?.mode === 'background' || next.review?.mode === 'drive' ? 'command results' : 'preview results'
  text('results', next.actions ? next.actions + ' ' + result + ' · ' + next.failed + ' failed' : '')
  if (starting) $('status').focus()
  approval(next)
  configure()
}

async function answer(approved: boolean) {
  if (!view?.confirmation || !view.review) return
  button('allow').disabled = button('deny').disabled = true
  try {
    render(await invoke<View>('confirm', { run: view.review.id, id: view.confirmation.id, approved }))
  } catch (error) {
    text('expires', String(error))
    button('deny').disabled = false
  }
}

function showReview(next: Review) {
  review = next
  text('review-context', context(next))
  text('review-text', next.routine ? next.text + '\n' + next.routine.plan.request : next.text)
  steps('review-steps', next.routine?.plan)
  text('disclosure', next.disclosure)
  const drive = next.mode === 'drive'
  show('drive-box', drive)
  input('drive-consent').checked = false
  button('start').disabled = drive
  text('start', next.demo ? 'Run sample' : drive ? 'Start Drive' : 'Share and start')
  show('stop-note', !next.demo)
  const modal = dialog('review')
  modal.showModal()
  if (modal.scrollHeight > modal.clientHeight) {
    $('review-title').focus()
    modal.scrollTop = 0
  } else button('cancel').focus()
}

async function prepare() {
  if (view?.active || dialog('review').open || refreshing || preparing) return
  preparing = true
  notice()
  compose.disabled = button('submit').disabled = true
  try {
    showReview(await invoke<Review>('prepare', {
      target: target.value, mode: modes.find(mode => mode.checked)?.value,
      text: editor.value.trim() || (target.value === 'demo' ? demoRequest : '')
    }))
  } catch (error) { notice(error) }
  finally {
    preparing = false
    compose.disabled = !!view?.active
    configure()
  }
}

async function start() {
  if (!review) return
  const drive = review.mode === 'drive' && input('drive-consent').checked
  if (review.mode === 'drive' && !drive) return
  const id = review.id
  const routine = !!review.routine
  review = undefined
  dialog('review').close()
  compose.disabled = true
  try {
    render(await invoke<View>('start', { review: id, drive }))
    if (!routine) editor.value = ''
  } catch (error) {
    compose.disabled = !!view?.active
    notice(error)
  }
  configure()
}

async function selectVendor() {
  const n = ++keyCheck
  const id = vendor.value as Vendor
  const plan = id === 'chatgpt'
  const usesKey = id !== 'fake' && !(id in local) && !plan
  input('model').value = id === 'fake' ? 'demo' : settings.provider === id ? settings.model : plan ? 'default' : ''
  input('model').required = id !== 'fake'
  input('key').value = ''
  input('key').placeholder = 'Enter API key'
  show('forget', false)
  show('key-box', usesKey)
  show('model-box', id !== 'fake')
  show('check-plan', plan)
  show('load-models', id in local || id === 'openrouter' || id === 'vercel')
  text('load-models', id in local ? 'List local models' : 'Load public vision models')
  text('model-info', '')
  $('model-list').replaceChildren()
  notice('', 'settings-error')
  text('vendor-info', id === 'fake' ? 'Scripted dry run with no network requests. No key required.'
    : plan ? 'Online via a trusted native Codex CLI. Sign in with ChatGPT. Your plan’s limits apply. Use default for the account model. Freefall checks sign-in and tool restrictions before capture.'
    : usesKey ? 'Online service. Your request and selected app data may leave this PC. Usage charges may apply.'
    : 'Start a vision model at localhost:' + local[id as keyof typeof local] + ' before submitting a request.')
  if (usesKey) {
    try {
      const stored = await invoke<boolean>('key_present', { provider: id })
      if (n !== keyCheck) return
      show('forget', stored)
      if (stored) input('key').placeholder = 'Key saved • Leave blank to keep it'
    } catch (error) { if (n === keyCheck) notice(error, 'settings-error') }
  }
}

function openSettings() {
  vendor.value = settings.provider
  input('companion').checked = settings.companion
  for (const name of ['history', 'recent', 'memory', 'notes'] as const) input(name + '-on').checked = settings.privacy[name]
  updateHistory()
  void selectVendor()
  dialog('preferences').showModal()
}

function updateHistory() {
  input('recent-on').disabled = !input('history-on').checked
  if (input('recent-on').disabled) input('recent-on').checked = false
}

async function checkProvider() {
  const id = vendor.value
  const n = ++keyCheck
  const plan = id === 'chatgpt'
  button('check-plan').disabled = button('load-models').disabled = button('save').disabled = true
  text('model-info', plan ? 'Checking sign-in…' : 'Loading model IDs without credentials…')
  notice('', 'settings-error')
  try {
    if (plan) {
      await service('checkPlan')
      if (n === keyCheck) text('model-info', 'Trusted Codex installation found. Signed in with ChatGPT.')
    } else {
      const ids = await service<string[]>('models', { provider: id })
      if (n !== keyCheck) return
      $('model-list').replaceChildren(...ids.map(value => new Option(value, value)))
      text('model-info', ids.length ? ids.length + ' models available. Select a vision model in the field above.' : 'No matching models found.')
      input('model').focus()
    }
  } catch (error) {
    if (n === keyCheck) { text('model-info', ''); notice(error, 'settings-error') }
  } finally { button('check-plan').disabled = button('load-models').disabled = button('save').disabled = false }
}

async function save() {
  if (saving || button('save').disabled) return
  const next = { provider: vendor.value as Vendor, model: input('model').value.trim(),
    companion: input('companion').checked,
    privacy: { history: input('history-on').checked, recent: input('recent-on').checked,
      notes: input('notes-on').checked, memory: input('memory-on').checked } }
  saving = true
  const controls = [...$('options').querySelectorAll<HTMLInputElement>('input:enabled, button:enabled, select:enabled')]
  for (const control of controls) control.disabled = true
  text('model-info', next.provider === 'chatgpt' ? 'Checking settings…' : 'Saving…')
  try {
    await invoke('save_settings', { settings: next, key: input('key').value })
    settings = next
    dialog('preferences').close()
    notice()
    configure()
  } catch (error) { notice(error, 'settings-error') }
  finally {
    input('key').value = ''
    saving = false
    for (const control of controls) control.disabled = false
    text('model-info', '')
  }
}

async function boot() {
  createIcons({ icons: { AppWindow, ArrowRight, BookOpen, CircleHelp, Layers, Mic, MousePointer2, RefreshCw, RotateCcw, ScanEye, Settings2, ShieldCheck, Signpost, Square, X }, attrs: { 'aria-hidden': 'true' } })
  await listen<View>('session', event => render(event.payload))
  await wireSpeech(transcript => {
    const draft = [editor.value.trim(), transcript].filter(Boolean).join(' ')
    editor.value = draft.slice(0, editor.maxLength)
    if (draft.length > editor.maxLength) notice('The transcript reached the 4,000 character limit. Review the draft before sharing.')
    configure()
    editor.focus()
  })
  const initial = await invoke<Initial>('initialize')
  settings = { ...settings, ...initial.settings }
  render(initial.view)
  notice(initial.warning ?? '')
  if (!view?.active) await refresh()
}

$('request').onsubmit = e => { e.preventDefault(); void prepare() }
const { editCandidate, openRoutines } = wireLibrary({
  choices: () => apps,
  target: () => target.value,
  privacy: () => settings.privacy,
  draft: (value, demo) => {
    editor.value = value
    if (demo) target.value = 'demo'
    else if (target.value === 'demo') target.value = ''
    modes[0].checked = true
    configure()
    editor.focus()
  },
  replay: async (name, target, mode) => {
    const next = await invoke<Review>('prepare_routine', { name, target, mode })
    dialog('collection').close()
    showReview(next)
  },
})
$('save-routine').onclick = () => {
  if (view?.review && view.candidate) editCandidate(view.review.id, view.candidate)
}
$('history-on').onchange = updateHistory
$('load-models').onclick = $('check-plan').onclick = () => void checkProvider()
$('help').onclick = () => dialog('intro').showModal()
$('intro-close').onclick = () => dialog('intro').close()
$('intro-model').onclick = () => { dialog('intro').close(); openSettings() }
$('intro-demo').onclick = () => {
  dialog('intro').close()
  target.value = 'demo'
  editor.value = demoRequest
  configure()
  void prepare()
}
$('drive-consent').onchange = () => { button('start').disabled = !input('drive-consent').checked }
$('toggle-marks').onclick = () => void drawings(!view?.paused)
$('clear-marks').onclick = () => void drawings(null)
async function drawings(paused: boolean | null) {
  if (!view?.review) return
  try { render(await invoke<View>('drawings', { run: view.review.id, paused })) }
  catch (error) { notice(error) }
}
$('options').onsubmit = e => { e.preventDefault(); void save() }
$('refresh').onclick = () => { notice(); void refresh() }
$('open-local').onclick = () => {
  notice('', 'launch-error')
  dialog('launcher').showModal()
}
$('launch-cancel').onclick = () => dialog('launcher').close()
dialog('launcher').oncancel = event => { if (button('launch').disabled) event.preventDefault() }
$('launch').onclick = async () => {
  const choice = $<HTMLSelectElement>('launch-choice')
  choice.disabled = button('launch').disabled = button('launch-cancel').disabled = true
  try {
    await invoke('open_local', { name: choice.value })
    dialog('launcher').close()
    notice()
    notice('Launch requested. Choose the app once it appears. Refresh apps if needed.', 'launch-status')
    modes[0].checked = true
    target.value = ''
    await refresh(true)
  } catch (error) { notice(error, 'launch-error') }
  finally { choice.disabled = button('launch').disabled = button('launch-cancel').disabled = false }
}
target.onchange = () => { notice('', 'launch-status'); configure() }
editor.oninput = configure
editor.onkeydown = event => {
  if (event.key === 'Enter' && event.ctrlKey && !event.repeat && !event.isComposing && !button('submit').disabled) {
    event.preventDefault()
    void prepare()
  }
}
$('example').onclick = () => {
  editor.value = target.value === 'demo' ? demoRequest : 'What can I do in this app?'
  editor.focus()
  configure()
}
$('settings').onclick = $('provider').onclick = openSettings
$('dismiss').onclick = $('back').onclick = () => dialog('preferences').close()
dialog('preferences').onclose = () => { input('key').value = ''; keyCheck++ }
dialog('preferences').oncancel = event => { if (saving) event.preventDefault() }
vendor.onchange = () => void selectVendor()
$('forget').onclick = async () => {
  try {
    await invoke('remove_key', { provider: vendor.value })
    show('forget', false)
    input('key').placeholder = 'Enter a replacement key'
    notice('Saved key removed from Windows Credential Manager.', 'settings-error')
  } catch (error) { notice(error, 'settings-error') }
}
$('cancel').onclick = () => dialog('review').close()
dialog('review').onclose = () => {
  if (dialog('review').open) return
  if (review) void invoke('discard_review', { review: review.id }).catch(error => notice(error))
  review = undefined
  text('review-context', '')
  text('review-text', '')
  steps('review-steps')
  input('drive-consent').checked = false
}
$('start').onclick = () => void start()
$('stop').onclick = $('halt').onclick = () => { void invoke('stop').catch(error => notice(error)) }
$('allow').onclick = () => void answer(true)
$('deny').onclick = () => void answer(false)
dialog('approval').oncancel = event => { event.preventDefault(); void answer(false) }
$('clear').onclick = async () => {
  try { render(await invoke<View>('clear')); notice() } catch (error) { notice(error) }
}
$('retry').onclick = () => {
  if (!view?.review) return
  if (view.review.routine) { openRoutines(); return }
  editor.value = view.review.text
  configure()
  editor.focus()
  void prepare()
}
void boot().catch(error => notice(error))
