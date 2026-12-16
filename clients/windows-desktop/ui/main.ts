import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { createIcons, AppWindow, ArrowRight, Layers, Mic, RefreshCw, RotateCcw, ScanEye, Settings2, ShieldCheck, Signpost, Square, X } from 'lucide'
import { wireSpeech } from './voice'

type Mode = 'dry-run' | 'guide' | 'background'
type Vendor = 'fake' | 'ollama' | 'lmstudio' | 'vllm' | 'openai' | 'anthropic' | 'gemini' | 'openrouter'
interface Settings { provider: Vendor; model: string }
interface Choice { id: string; name: string; pid: number }
interface Review { id: number; scope: string; provider: string; mode: Mode; text: string; disclosure: string; demo: boolean }
interface Confirmation { id: string; summary: string; remainingMs: number }
interface View {
  revision: number; active: boolean; sharing: boolean; review: Review | null; status: string
  replies: string[]; actions: number; failed: number; error: string | null; confirmation: Confirmation | null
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
const modeLabel = { 'dry-run': 'Dry run', guide: 'Guide', background: 'Background' }
const local = { ollama: 11434, lmstudio: 1234, vllm: 8000 }
const demoRequest = 'Show me a sample dry run.'
let settings: Settings = { provider: 'fake', model: 'demo' }
let view: View | undefined
let review: Review | undefined
let refreshing = false
let saving = false
let approvalTimer: number | undefined
let approvalKey = ''
let keyCheck = 0

function notice(error: unknown = '', id = 'alert') {
  text(id, String(error))
  show(id, !!error)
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
    : scripted ? 'The demo script can preview this app. Select a model in Settings for Guide or Background.'
    : 'Only windows of this process on one display are shared, including accessibility text.')
  text('provider', demo ? 'Offline demo' : settings.provider + ' · ' + settings.model)
  editor.placeholder = demo ? demoRequest : 'For example, show me where to change the font size.'
  button('submit').disabled = refreshing || !target.value || (!demo && !editor.value.trim())
}

async function refresh() {
  if (refreshing || view?.active) return
  refreshing = true
  button('refresh').disabled = true
  configure()
  try {
    const choices = await invoke<Choice[]>('app_choices')
    const wasDemo = target.value === 'demo'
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
    return
  }
  text('summary', c.summary)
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
  show('welcome', !next.review)
  show('activity', !!next.review)
  show('stop', next.active)
  show('clear', !next.active)
  show('retry', !!next.review && !next.active)
  text('privacy', next.sharing ? 'Sharing one app' : 'Sharing off')
  $('sharing').classList.toggle('live', next.sharing)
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
  const result = next.review?.mode === 'background' ? 'command results' : 'preview results'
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

async function prepare() {
  if (view?.active || dialog('review').open || refreshing) return
  notice()
  button('submit').disabled = true
  try {
    review = await invoke<Review>('prepare', {
      target: target.value, mode: modes.find(mode => mode.checked)?.value,
      text: editor.value.trim() || (target.value === 'demo' ? demoRequest : '')
    })
    text('review-context', context(review))
    text('review-text', review.text)
    text('disclosure', review.disclosure)
    text('start', review.demo ? 'Run sample' : 'Share and start')
    show('stop-note', !review.demo)
    dialog('review').showModal()
  } catch (error) { notice(error) }
  finally { configure() }
}

async function start() {
  if (!review) return
  const id = review.id
  review = undefined
  dialog('review').close()
  compose.disabled = true
  try {
    render(await invoke<View>('start', { review: id }))
    editor.value = ''
  } catch (error) {
    compose.disabled = !!view?.active
    notice(error)
  }
  configure()
}

async function selectVendor() {
  const n = ++keyCheck
  const id = vendor.value as Vendor
  const hosted = id !== 'fake' && !(id in local)
  input('model').value = id === 'fake' ? 'demo' : settings.provider === id ? settings.model : ''
  input('model').required = id !== 'fake'
  input('key').value = ''
  input('key').placeholder = 'Enter API key'
  show('forget', false)
  show('key-box', hosted)
  show('model-box', id !== 'fake')
  notice('', 'settings-error')
  text('vendor-info', id === 'fake' ? 'Scripted dry run with no network requests. No key required.'
    : hosted ? 'Online service. Your request and selected app data may leave this PC. Usage charges may apply.'
    : 'Start a vision model at localhost:' + local[id as keyof typeof local] + ' before submitting a request.')
  if (hosted) {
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
  void selectVendor()
  dialog('preferences').showModal()
}

async function save() {
  if (saving) return
  const next = { provider: vendor.value as Vendor, model: input('model').value.trim() }
  saving = true
  button('save').disabled = true
  try {
    await invoke('save_settings', { settings: next, key: input('key').value })
    settings = next
    dialog('preferences').close()
    notice()
    configure()
  } catch (error) { notice(error, 'settings-error') }
  finally {
    input('key').value = ''
    saving = button('save').disabled = false
  }
}

async function boot() {
  createIcons({ icons: { AppWindow, ArrowRight, Layers, Mic, RefreshCw, RotateCcw, ScanEye, Settings2, ShieldCheck, Signpost, Square, X }, attrs: { 'aria-hidden': 'true' } })
  await listen<View>('session', event => render(event.payload))
  await wireSpeech(transcript => {
    const draft = [editor.value.trim(), transcript].filter(Boolean).join(' ')
    editor.value = draft.slice(0, editor.maxLength)
    if (draft.length > editor.maxLength) notice('The transcript reached the 4,000 character limit. Review the draft before sharing.')
    configure()
    editor.focus()
  })
  const initial = await invoke<Initial>('initialize')
  settings = initial.settings
  render(initial.view)
  notice(initial.warning ?? '')
  if (!view?.active) await refresh()
}

$('request').onsubmit = e => { e.preventDefault(); void prepare() }
$('options').onsubmit = e => { e.preventDefault(); void save() }
$('refresh').onclick = () => { notice(); void refresh() }
target.onchange = configure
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
  if (review) void invoke('discard_review', { review: review.id }).catch(error => notice(error))
  review = undefined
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
  editor.value = view.review.text
  configure()
  editor.focus()
  void prepare()
}
void boot().catch(error => notice(error))
