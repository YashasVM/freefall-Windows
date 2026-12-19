import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { createIcons, AppWindow, ArrowRight, BookOpen, CircleHelp, Layers, Mic, MousePointer2, RefreshCw, RotateCcw, ScanEye, Settings2, ShieldCheck, Signpost, Square, X } from 'lucide'
import { wireSpeech } from './voice'
import { service, steps, wireLibrary, type Plan, type Privacy, type Routine } from './library'

type Mode = 'dry-run' | 'guide' | 'background' | 'drive'
type Vendor = 'fake' | 'ollama' | 'lmstudio' | 'vllm' | 'openai' | 'anthropic' | 'gemini' | 'openrouter' | 'vercel' | 'chatgpt'
interface Settings { profile?: string; provider: Vendor; model: string; privacy: Privacy; companion: boolean; pace?: number; shortcut?: number; instructions?: string }
interface Choice { id: string; name: string; pid: number }
interface Review { id: number; scope: string; provider: string; mode: Mode; text: string; disclosure: string; demo: boolean; routine?: Routine }
interface Confirmation { id: string; summary: string; remainingMs: number }
interface View {
  revision: number; active: boolean; sharing: boolean; review: Review | null; status: string
  replies: string[]; actions: number; failed: number; error: string | null; confirmation: Confirmation | null
  warning?: string; candidate?: Plan; paused?: boolean
}
interface Initial { displays?: [number,string][]; profiles?: string[]; settings: Settings; view: View; warning: string | null }

const $ = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T
const text = (id: string, value: string) => { $(id).textContent = value }
const show = (id: string, visible: boolean) => { $(id).hidden = !visible }
const button = (id: string) => $<HTMLButtonElement>(id)
const input = (id: string) => $<HTMLInputElement>(id)
const dialog = (id: string) => $<HTMLDialogElement>(id)
const target = $<HTMLSelectElement>('target')
const profile = $<HTMLSelectElement>('profile')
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
let listening = false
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

const display = $<HTMLSelectElement>('desktop-display')
const allowedApps = $<HTMLSelectElement>('allowed-apps')
const desktopTarget = () => display.value === '1' ? 'primary-desktop' : 'desktop:' + display.value
function canPlan(value:string) {
  return settings.provider !== 'fake' && value.trim().includes(' ')
}

function quickCommand(value: string) {
  const line = value.trim().replace(/\s+/g, ' ')
    .replace(/^(?:(?:um|uh|like|okay|ok|hey|powerdive|please|just|(?:can|could|would) you),? )+/i, '')
    .replace(/(?:,? please)?[.!?]*$/i, '')
    .replace(/^(?:look for|find|search for|locate) (.+) and (?:open|launch) it$/i, 'open $1')
    .replace(/^(open|launch|start) (?:the )?(?:app|application|program) (?:called|named) /i, '$1 ')
  if (/^(?:open a new tab|reopen (?:the )?last (?:closed )?tab|go to (?:the )?(?:first|second|third|fourth|fifth|sixth|seventh|eighth) tab|find on (?:the )?page)$/i.test(line)) return {text:value}
  if (/^(?:(?:open|show|launch|start) (?:the )?(?:windows )?(?:(?:(?:display|audio|sound|bluetooth|wi-fi|wifi|notifications?|apps|mouse|storage|update) )?settings|installed apps|update)|(?:what is|what's|show) my display scale|open display settings and (?:read|report) the current scale)$/i.test(line)) return { text: value }
  if (/^type .+/iu.test(line)) return { text: value }
  if (/\b(?:and|then|except|unless|or|without|after|before|instead|not|don['’]t)\b/i.test(line)) return
  if (/^(?:select all|undo|redo|copy|paste|save|find|(?:open |switch to |go to |reopen )?(?:the )?(?:new |next |previous |last |closed |first |second |third |fourth |fifth |[1-9] )?tab(?: [1-9])?|switch to .+|focus .+)$/iu.test(line)) return {text:value}
  if (/^open (?:a |the )?(?:downloads|documents|pictures|videos|music|desktop) folder$/i.test(line)) {
    return {close:false,local:true,name:line.split(' ').at(-2)!}
  }
  const windowAction = /^(?:unminimi[sz]e|minimi[sz]e|maximi[sz]e|restore)(?: [\p{L}\p{N} ()+'’-]+)?$/iu
  const closeWindow = /^(?:close|quit|exit) (?:it|(?:the |my )?(?:current |active |foreground |this |that )?(?:window|app))$/i
  const navigation = /^(?:back|forward|scroll(?: [\w ]+)?|go (?:back|forward)(?: a page)?|go to (?:the )?(?:top|bottom)|page (?:up|down)|(?:refresh|reload)(?: (?:the )?page)?)$/i
  const inspect = /^(?:show links|read the links|describe (?:the |my )?screen|list (?:the )?(?:visible )?links|what(?:['’]s| is) on (?:the |my )?screen)$/i
  const element = /^(?:click(?: on)? [\p{L}\p{N} #+'’-]+|(?:open|go to|follow|select|tap|press) (?:the )?(?:visible )?(?:(?:link|result|button|search result) [\p{L}\p{N} #+'’-]+|[\p{L}\p{N} #+'’-]+ (?:link|result|button)))$/iu
  if ([windowAction, closeWindow, navigation, inspect, element].some(pattern => pattern.test(line))) {
    return { text: value }
  }
  const match = /^(open(?: up)?|launch|start|close|quit|exit) (?:the )?([\p{L}\p{N} ().,+-]{1,80})$/iu.exec(line)
  if (!match) return
  const close = /^(close|quit|exit)$/i.test(match[1])
  const name = match[2].trim().replace(/(?: app)?(?: for me)?$/i, '')
  const key = name.toLowerCase().replace(/ /g, '')
  const folders: Record<string,string> = {recyclebin:'Recycle Bin',recyclingbin:'Recycle Bin',trash:'Recycle Bin',trashbin:'Recycle Bin',thispc:'This PC',mycomputer:'This PC',mypc:'This PC',thiscomputer:'This PC',explorer:'File Explorer',windowsexplorer:'File Explorer',fileexplorer:'File Explorer',downloads:'Downloads',documents:'Documents',desktop:'Desktop',pictures:'Pictures',music:'Music',videos:'Videos'}
  const folder = key.replace(/folder$/, '')
  if (!close && Object.hasOwn(folders, folder)) return { close, name: folders[folder], local: true }
  if (/,/.test(name) || (close && /[.]/.test(name))) return
  if (['zen', 'zenbrowser'].includes(key)) return { close, name: close ? 'zen' : 'Zen Browser', local: true }
  const aliases: Record<string, [string, string]> = {
    paint: ['Paint', 'mspaint'], calculator: ['Calculator', 'CalculatorApp'],
    chrome: ['Google Chrome', 'chrome'], googlechrome: ['Google Chrome', 'chrome'],
    edge: ['Microsoft Edge', 'msedge'], microsoftedge: ['Microsoft Edge', 'msedge'],
    vscode: ['Visual Studio Code', 'Code'], visualstudiocode: ['Visual Studio Code', 'Code'],
    firefox: ['Firefox', 'firefox'], settings: ['Settings', 'SystemSettings'],
    word: ['Word', 'WINWORD'], powerpoint: ['PowerPoint', 'POWERPNT']
  }
  if (Object.prototype.hasOwnProperty.call(aliases, key) && (close || key !== 'calculator')) {
    return { close, name: aliases[key][close ? 1 : 0], local: ['chrome','googlechrome','edge','microsoftedge','vscode','visualstudiocode'].includes(key) }
  }
  if (!close && key === 'obsstudio') return {close, name, local: false}
  const local = [...$<HTMLSelectElement>('launch-choice').options].find(o => o.value.toLowerCase() === name.toLowerCase())
  return { close, name: local?.value ?? name, local: !!local }
}

async function quick(command: NonNullable<ReturnType<typeof quickCommand>>) {
  if (listening || view?.active || preparing || refreshing || target.value || document.querySelector('dialog[open]')) return
  preparing = compose.disabled = true
  notice()
  try {
    if ('text' in command) {
      notice('Running command…', 'launch-status')
      const result = await invoke<string>('desktop_control', { text: command.text })
      editor.value = ''
      notice(result, 'launch-status')
      return
    }
    const { name, close, local } = command
    notice((close ? 'Closing ' : 'Opening ') + name + '…', 'launch-status')
    if (close) await invoke('close_local', { name })
    else if (local) {
      try { await invoke('open_local', { name }) }
      catch (failure) {
        if (!['Microsoft Edge','Google Chrome','Visual Studio Code'].includes(name)) throw failure
        await service('openInstalled', { name })
      }
    }
    else await service('openInstalled', { name })
    editor.value = ''
    notice((close ? 'Close requested for ' : 'Launch requested for ') + name + '.', 'launch-status')
    await refresh(true)
  } catch (error) {
    notice('', 'launch-status')
    if ('name' in command && !command.close && settings.provider !== 'fake' && String(error).includes('No unique app')) {
      try { showReview(await invoke<Review>('prepare', { target: desktopTarget(), mode: 'drive', text: 'Open ' + command.name })) }
      catch (failure) { notice(failure) }
    } else if ('text' in command && settings.provider !== 'fake' && /^No visible|^Try a single/.test(String(error))) {
      try { showReview(await invoke<Review>('prepare', { target: desktopTarget(), mode: 'drive', text: command.text })) }
      catch (failure) { notice(failure) }
    } else notice(error)
  }
  finally {
    preparing = false
    compose.disabled = !!view?.active
    configure()
  }
}

function configure() {
  const demo = target.value === 'demo'
  const scripted = !target.value || demo || settings.provider === 'fake'
  const quickMode = !target.value
  show('modes', !quickMode)
  show('input-scope', quickMode && settings.provider !== 'fake')
  show('display-picker', quickMode && display.options.length > 1)
  display.disabled = listening || preparing || !!view?.active
  text('scope-label', quickMode ? 'Work in a window' : target.selectedOptions[0]?.textContent ?? 'Window task')
  show('example', !quickMode)
  show('shortcut', !quickMode)
  text('submit-label', quickMode ? 'Run command' : 'Review task')
  for (const mode of modes) mode.disabled = scripted && mode.value !== 'dry-run'
  if (scripted) modes[0].checked = true
  button('live-toggle').disabled = !listening && (preparing || refreshing || !!view?.active)
  text('scope-note', quickMode ? 'Hold Ctrl+Shift+Space with push-to-talk enabled, or use the mic. Try “open Zen browser”, “scroll down”, “list links” or “click the first result”. Commands run on release.'
    : demo ? 'Offline sample • No screen capture or input. Choose an app to use your model.'
    : scripted ? 'The demo script can preview this app. Choose a model in Settings for Guide, Background or Drive.'
    : 'Only windows of this process on one display are shared, including accessibility text.')
  text('provider', demo ? 'Offline demo' : settings.provider === 'chatgpt' && settings.model === 'gpt-6-luna'
    ? 'Luna · Fast' : settings.provider === 'chatgpt' && settings.model === 'gpt-6.1-terra'
    ? 'Terra · Standard' : settings.provider === 'fake' ? 'Choose a model' : settings.model)
  button('provider').disabled = listening || !!view?.active
  editor.placeholder = quickMode ? 'What would you like to do?' : demo ? demoRequest : 'For example, show me where to change the font size.'
  button('submit').disabled = preparing || refreshing || (quickMode ? !quickCommand(editor.value) && !canPlan(editor.value) : !demo && !editor.value.trim())
}

async function refresh(reset = false) {
  if (refreshing || view?.active) return
  refreshing = true
  button('refresh').disabled = true
  configure()
  try {
    const choices = await invoke<Choice[]>('app_choices')
    apps = choices
    allowedApps.replaceChildren(...choices.map(a => new Option(a.name + ' · PID ' + a.pid, a.id)))
    const wasDemo = !reset && target.value === 'demo'
    target.replaceChildren(new Option('Sample workspace', 'demo'))
    const empty = new Option('Quick Commands · Apps and desktop', '')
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
  compose.disabled = next.active || listening
  button('provider').disabled = button('settings').disabled = next.active || listening
  button('live-toggle').disabled = next.active && !listening
  button('help').disabled = button('library').disabled = next.active || listening
  show('live-bar', listening || !next.active)
  show('activity', !!next.review)
  show('stop', next.active)
  show('clear', !next.active)
  show('retry', !!next.review && !next.active)
  show('save-routine', !next.active && next.status === 'Completed' && !!next.candidate && !next.failed)
  show('marks', next.sharing && next.review?.mode !== 'drive')
  text('toggle-marks', next.paused ? 'Resume drawings' : 'Pause drawings')
  text('privacy', listening ? next.sharing ? 'Drive · primary desktop' : 'Listening' : next.sharing ? next.review?.mode === 'drive' ? 'Drive · sharing one app' : 'Sharing one app' : 'Sharing off')
  $('sharing').classList.toggle('live', listening || !!next.sharing)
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
  if (listening || view?.active || dialog('review').open || refreshing || preparing) return
  const allowed = target.value || settings.provider === 'fake' ? [] : [...allowedApps.selectedOptions].map(o => o.value)
  if (!target.value && !allowed.length) {
    const command = quickCommand(editor.value)
    if (command) { await quick(command); return }
    if (!canPlan(editor.value)) return
  }
  preparing = true
  notice()
  compose.disabled = button('submit').disabled = true
  try {
    showReview(await invoke<Review>('prepare', {
      ...(allowed.length ? {allowed} : {}),
      target: target.value || desktopTarget(), mode: target.value ? modes.find(mode => mode.checked)?.value : 'drive',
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
  input('model').value = id === 'fake' ? 'demo' : settings.provider === id ? settings.model : plan ? 'gpt-6-luna' : ''
  input('model').required = id !== 'fake'
  input('key').value = ''
  input('key').placeholder = 'Enter API key'
  show('forget', false)
  show('key-box', usesKey)
  show('model-box', id !== 'fake')
  show('plan', plan)
  profile.value = settings.profile ?? ''
  if (profile.selectedIndex < 0 && settings.profile) {
    profile.add(new Option(settings.profile + ' (unavailable)', settings.profile, false, true))
  }
  resetPlan()
  show('load-models', plan || id in local || id === 'openrouter' || id === 'vercel')
  text('load-models', plan ? 'List Codex models' : id in local ? 'List local models' : 'Load public vision models')
  text('model-info', '')
  $('model-list').replaceChildren(...(plan ? ['gpt-6-luna', 'gpt-6.1-terra', 'default'].map(id => new Option(id, id)) : []))
  notice('', 'settings-error')
  text('vendor-info', id === 'fake' ? 'Scripted dry run with no network requests. No key required.'
    : plan ? 'Luna requests priority and can use more of your plan. Terra uses standard priority. Usage is shared across Codex. Your profile and model stay selected until you change them.'
    : usesKey ? 'Online service. Your request and selected app data may leave this PC. Usage charges may apply.'
    : 'Start a vision model at localhost:' + local[id as keyof typeof local] + ' before submitting a request.')
  if (usesKey) {
    try {
      const stored = await invoke<boolean>('key_present', { provider: id })
      if (n !== keyCheck) return
      show('forget', stored)
      if (stored) input('key').placeholder = 'Key saved • Leave blank to keep it'
    } catch (error) { if (n === keyCheck) { show('forget', true); notice(error, 'settings-error') } }
  }
}

function openSettings() {
  show('forget-live', !!oneClick)
  vendor.value = settings.provider
  input('companion').checked = settings.companion
  input('pace').value = String(settings.pace ?? 0)
  input('launcher-key').value = String(settings.shortcut ?? 0)
  input('instructions').value = settings.instructions ?? ''
  for (const name of ['history', 'recent', 'memory', 'notes'] as const) input(name + '-on').checked = settings.privacy[name]
  updateHistory()
  void selectVendor()
  dialog('preferences').showModal()
  if (vendor.value === 'chatgpt') void checkProvider()
}

function updateHistory() {
  input('recent-on').disabled = !input('history-on').checked
  if (input('recent-on').disabled) input('recent-on').checked = false
}

type PlanStatus = { models: string[]; windows: { minutes: number; remaining: number; reset?: number }[] }
const presets = [...document.querySelectorAll<HTMLButtonElement>('#presets button')]
function markModel() {
  for (const option of presets) option.setAttribute('aria-pressed', String(input('model').value === option.dataset.model))
}
function resetPlan() {
  $('usage').replaceChildren()
  for (const option of presets) option.disabled = false
  markModel()
}
for (const option of presets) option.onclick = () => {
  input('model').value = option.dataset.model!
  markModel()
}
input('model').oninput = markModel
profile.onchange = () => { resetPlan(); void checkProvider() }
$('login').onclick = () => void checkProvider(false, true)

function renderPlan(plan: PlanStatus) {
  $('usage').replaceChildren(...plan.windows.map(w => {
    const row = document.createElement('div')
    const period = w.minutes === 10080 ? 'Weekly' : w.minutes ? w.minutes / 60 + 'h' : 'Plan'
    row.textContent = period + ' · ' + w.remaining + '% left'
    const meter = document.createElement('progress')
    meter.max = 100
    meter.value = w.remaining
    meter.setAttribute('aria-label', period + ' remaining')
    row.append(meter)
    if (w.reset) row.title = 'Resets ' + new Date(w.reset * 1000).toLocaleString()
    return row
  }))
  if (plan.models.length) {
    $('model-list').replaceChildren(...plan.models.map(id => new Option(id, id)))
    for (const option of presets) option.disabled = !plan.models.includes(option.dataset.model!)
  }
  text('model-info', plan.windows.length ? 'Signed in with ChatGPT.' : 'Signed in. Usage is unavailable.')
}

async function checkProvider(list = false, login = false) {
  const id = vendor.value
  const n = ++keyCheck
  const plan = id === 'chatgpt'
  profile.disabled = button('login').disabled = button('check-plan').disabled = button('load-models').disabled = button('save').disabled = true
  text('model-info', plan && list ? 'Reading Codex model list…' : plan ? 'Checking sign-in…' : 'Loading model IDs without credentials…')
  notice('', 'settings-error')
  try {
    if (plan && !list) {
      resetPlan()
      const params = { profile: profile.value }
      if (login) {
        text('model-info', 'Complete sign-in in your browser if prompted…')
        await service('login', params)
      }
      const status = await service<PlanStatus>('planStatus', params)
      if (n === keyCheck) renderPlan(status)
    } else {
      const ids = await service<string[]>('models', { provider: id, ...(plan ? { profile: profile.value } : {}) })
      if (n !== keyCheck) return
      $('model-list').replaceChildren(...ids.map(value => new Option(value, value)))
      text('model-info', ids.length ? ids.length + ' models available. Select a vision model in the field above.' : 'No matching models found.')
      input('model').focus()
    }
  } catch (error) {
    if (n === keyCheck) { text('model-info', ''); notice(error, 'settings-error') }
  } finally { profile.disabled = button('login').disabled = button('check-plan').disabled = button('load-models').disabled = button('save').disabled = false }
}

async function save() {
  if (saving || button('save').disabled) return
  const next = { ...(vendor.value === 'chatgpt' ? { profile: profile.value } : {}), provider: vendor.value as Vendor, model: input('model').value.trim(),
    companion: input('companion').checked,
    pace: Number(input('pace').value), shortcut: Number(input('launcher-key').value),
    instructions: input('instructions').value.trim(),
    privacy: { history: input('history-on').checked, recent: input('recent-on').checked,
      notes: input('notes-on').checked, memory: input('memory-on').checked } }
  if (next.provider === 'chatgpt' && presets.some(p => p.disabled && p.dataset.model === next.model)) {
    notice('Choose a model available on this profile.', 'settings-error')
    return
  }
  saving = true
  const controls = [...$('options').querySelectorAll<HTMLInputElement>('input:enabled, button:enabled, select:enabled')]
  for (const control of controls) control.disabled = true
  text('model-info', next.provider === 'chatgpt' ? 'Checking settings…' : 'Saving…')
  try {
    await invoke('save_settings', { settings: next, key: input('key').value })
    if (next.provider === 'chatgpt' && target.value === 'demo') target.value = ''
    if (input('key').value || liveScope(settings) !== liveScope(next) || (settings.instructions ?? '') !== next.instructions) forgetLive()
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

function liveState(active: boolean) {
  listening = active
  button('provider').disabled = active || !!view?.active
  text('live-label', active ? 'Stop listening' : 'Start listening')
  $('live-toggle').classList.toggle('listening', active)
  show('live-bar', active || !view?.active)
  text('live-status', active ? 'Listening across apps · say “stop listening” to end' : 'Select the waveform to talk, or type a task')
  text('privacy', active ? 'Listening' : 'Sharing off')
  compose.disabled = button('settings').disabled = button('help').disabled = button('library').disabled = active || !!view?.active
  button('live-toggle').disabled = !active && !!view?.active
  $('sharing').classList.toggle('live', active)
}

let speechModel = ''
let oneClick = ''
let automatic = false
const liveScope = ({ provider, model, privacy, companion, profile } = settings) =>
  JSON.stringify(['foreground-uia-v2', display.value, provider, model, profile, speechModel, privacy.history, privacy.recent, privacy.memory, privacy.notes, companion])
const consentKey = 'powerdive.live.v1'
function forgetLive() {
  oneClick = ''
  automatic = false
  try { window.localStorage.removeItem(consentKey) } catch { /* Session-only storage */ }
  show('forget-live', false)
}
$('forget-live').onclick = forgetLive
function restoreLive() {
  try {
    const saved = JSON.parse(window.localStorage.getItem(consentKey) ?? 'null')
    if (saved?.scope === liveScope()) {
      oneClick = saved.scope
      automatic = false
      window.localStorage.setItem(consentKey, JSON.stringify({ scope: oneClick }))
    } else if (saved) forgetLive()
  } catch { /* Storage unavailable. Keep the first-start review. */ }
}
function requestLive() {
  if (listening || preparing || refreshing || view?.active || document.querySelector('dialog[open]')) return
  if (oneClick === liveScope()) { void startLive(); return }
  const localOnly = settings.provider === 'fake'
  show('live-local', localOnly)
  show('live-remote', !localOnly)
  text('live-start', localOnly ? 'Listen for local commands' : 'Listen and control desktop')
  input('remember-live').checked = true
  show('automatic-option', !localOnly)
  input('automatic').checked = false
  text('live-audio', speechModel === 'codex:dictation'
    ? 'After each pause, Powerdive sends the speech clip to OpenAI using your Codex sign-in.'
    : 'Speech is recognized on this PC.')
  text('live-display', display.selectedOptions[0].text)
  text('live-provider', settings.provider + ' · ' + settings.model)
  dialog('live-consent').showModal()
}
$('live-toggle').onclick = () => {
  if (listening) void invoke('stop').catch(error => notice(error))
  else requestLive()
}
$('live-cancel').onclick = () => dialog('live-consent').close()
$('live-start').onclick = () => {
  if (listening || !dialog('live-consent').open) return
  dialog('live-consent').close()
  automatic = settings.provider !== 'fake' && input('automatic').checked
  oneClick = input('remember-live').checked ? liveScope() : ''
  if (oneClick) {
    try { window.localStorage.setItem(consentKey, JSON.stringify({ scope: oneClick })) }
    catch { notice('This choice will last until Powerdive quits.') }
  }
  void startLive()
}
async function startLive() {
  notice()
  liveState(true)
  try { await invoke('listen_desktop', { automatic, ...(display.value === '1' ? {} : { display: Number(display.value) }) }) }
  catch (error) {
    notice(error)
    if (String(error).includes('save voice preferences')) {
      liveState(false)
      button('voice').click()
    }
  }
  finally { liveState(false); configure() }
}

async function boot() {
  createIcons({ icons: { AppWindow, ArrowRight, BookOpen, CircleHelp, Layers, Mic, MousePointer2, RefreshCw, RotateCcw, ScanEye, Settings2, ShieldCheck, Signpost, Square, X }, attrs: { 'aria-hidden': 'true' } })
  await listen<View>('session', event => render(event.payload))
  await listen('handsfree-request', requestLive)
  await listen('shortcut-unavailable', () => notice('Shortcut already in use. Choose another shortcut in Settings.'))
  await wireSpeech(transcript => {
    const command = quickCommand(transcript)
    if (command && !allowedApps.selectedOptions.length && !document.querySelector('dialog[open]') && !target.value && !editor.value.trim() && !refreshing && !preparing) {
      void quick(command)
      return
    }
    const draft = [editor.value.trim(), transcript].filter(Boolean).join(' ')
    editor.value = draft.slice(0, editor.maxLength)
    if (draft.length > editor.maxLength) notice('The transcript reached the 4,000 character limit. Review the draft before sharing.')
    configure()
    editor.focus()
  }, id => {
    if (speechModel && id !== speechModel) forgetLive()
    speechModel = id
    button('voice').title = id === 'codex:dictation' ? 'OpenAI dictation · Codex' : 'Voice settings and dictation'
  })
  const initial = await invoke<Initial>('initialize')
  settings = { ...settings, ...initial.settings }
  let expanded = false
  const resize = new MutationObserver(() => {
    const next = !!document.querySelector('dialog[open], #advanced[open], #activity:not([hidden])')
    if (expanded === next) return
    expanded = next
    void invoke('expand_panel', { expanded }).catch(() => { /* The panel also scrolls. */ })
  })
  if ('__TAURI_INTERNALS__' in window) resize.observe(document.body, { subtree: true, attributes: true, attributeFilter: ['open', 'hidden'] })
  for (const name of initial.profiles ?? []) profile.add(new Option(name, name))
  for (const [id,label] of initial.displays ?? []) if (id !== 1) display.add(new Option(label, String(id)))
  display.onchange = forgetLive
  restoreLive()
  render(initial.view)
  notice(initial.warning ?? '')
  if (!view?.active) await refresh(true)
  button('live-toggle').disabled = !!view?.active
}

$('request').onsubmit = e => { e.preventDefault(); void prepare() }
const { editCandidate, openRoutines } = wireLibrary({
  choices: () => apps,
  target: () => target.value,
  privacy: () => settings.privacy,
  draft: (value, demo) => {
    editor.value = value
    if (demo) { target.value = 'demo'; $<HTMLDetailsElement>('advanced').open = true }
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
$('load-models').onclick = () => void checkProvider(true)
$('check-plan').onclick = () => void checkProvider()
$('help').onclick = () => dialog('intro').showModal()
$('intro-close').onclick = () => dialog('intro').close()

interface DiagEvent { ts: string; kind: string; level: string; fields: Record<string, unknown> }
interface DiagSummary {
  dir: string; voiceDir: string; runsDir: string; voiceCount: number; failureCount: number
  runLogs: string[]; events: DiagEvent[]
}
let diagTab: 'failures' | 'voice' | 'all' = 'failures'
let diagData: DiagSummary | undefined

function renderDiagnostics() {
  if (!diagData) return
  text('diag-paths', `Logs: ${diagData.dir}  ·  Voice WAVs: ${diagData.voiceCount}  ·  Failures: ${diagData.failureCount}  ·  Brain runs: ${diagData.runLogs.length}`)
  const list = $('diag-items')
  list.replaceChildren()
  const filtered = diagData.events.filter(ev =>
    diagTab === 'failures' ? (ev.level === 'error' || ev.level === 'warn')
      : diagTab === 'voice' ? ev.kind === 'voice.utterance'
        : true
  )
  if (!filtered.length) {
    const empty = document.createElement('p')
    empty.className = 'hint'
    empty.textContent = diagTab === 'failures' ? 'No failures or warnings recorded yet.' : diagTab === 'voice' ? 'No voice clips recorded yet.' : 'No diagnostic events recorded yet.'
    list.append(empty)
    return
  }
  for (const ev of filtered) {
    const item = document.createElement('div')
    item.className = `diag-item diag-${ev.level}`
    const head = document.createElement('div')
    head.className = 'diag-head'
    const tag = document.createElement('strong')
    tag.textContent = `[${ev.level.toUpperCase()}] ${ev.kind}`
    const stamp = document.createElement('small')
    stamp.textContent = ev.ts.replace('T', ' ').replace('Z', '')
    head.append(tag, stamp)
    const body = document.createElement('pre')
    body.className = 'diag-body'
    if (ev.kind === 'voice.utterance') {
      const f = ev.fields
      const lines = [
        `source=${String(f.source ?? '')}  outcome=${String(f.outcome ?? '')}  ${String(f.durationMs ?? 0)}ms  rms=${String(f.rms ?? 0)}  muted=${String(f.muted ?? false)}`,
        `raw: ${String(f.rawText ?? '')}`,
        f.normalizedText && f.normalizedText !== f.rawText ? `normalized: ${String(f.normalizedText)}` : '',
        f.error ? `error: ${String(f.error)}` : '',
        f.wavPath ? `wav: ${String(f.wavPath)}` : '',
      ].filter(Boolean)
      body.textContent = lines.join('\n')
    } else {
      body.textContent = JSON.stringify(ev.fields, null, 2)
    }
    item.append(head, body)
    list.append(item)
  }
}

async function loadDiagnostics() {
  text('diag-status', 'Loading…')
  try {
    diagData = await invoke<DiagSummary>('diagnostics_summary')
    text('diag-status', '')
    renderDiagnostics()
  } catch (error) {
    text('diag-status', String(error))
  }
}

$('logs').onclick = () => { dialog('diagnostics').showModal(); void loadDiagnostics() }
$('diag-close').onclick = () => dialog('diagnostics').close()
$('diag-refresh').onclick = () => void loadDiagnostics()
$('diag-open').onclick = async () => {
  try { await invoke('diagnostics_open_folder') } catch (error) { text('diag-status', String(error)) }
}
$('diag-export').onclick = async () => {
  try {
    const path = await invoke<string>('diagnostics_export_report')
    text('diag-status', `Saved report: ${path}`)
  } catch (error) { text('diag-status', String(error)) }
}
$('diag-clear').onclick = async () => {
  try {
    diagData = await invoke<DiagSummary>('diagnostics_clear')
    text('diag-status', 'Cleared diagnostics logs and voice clips.')
    renderDiagnostics()
  } catch (error) { text('diag-status', String(error)) }
}
for (const tabBtn of document.querySelectorAll<HTMLButtonElement>('[data-diag-tab]')) {
  tabBtn.onclick = () => {
    diagTab = (tabBtn.dataset.diagTab as 'failures' | 'voice' | 'all') ?? 'failures'
    for (const b of document.querySelectorAll<HTMLButtonElement>('[data-diag-tab]')) {
      b.setAttribute('aria-pressed', String(b === tabBtn))
    }
    renderDiagnostics()
  }
}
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
document.addEventListener('keydown', event => {
  if (event.ctrlKey && event.key.toLowerCase() === 'd' && !event.repeat && !document.querySelector('dialog[open]')) {
    event.preventDefault()
    button('live-toggle').click()
  }
})
editor.onkeydown = event => {
  if (event.key === 'Enter' && (event.ctrlKey || (!target.value && !event.shiftKey)) && !event.repeat && !event.isComposing && !button('submit').disabled) {
    event.preventDefault()
    void prepare()
  }
}
$('example').onclick = () => {
  editor.value = !target.value ? 'Open Zen browser' : target.value === 'demo' ? demoRequest : 'What can I do in this app?'
  editor.focus()
  configure()
}
$('settings').onclick = $('provider').onclick = openSettings
interface TrainingRow {
  time_ms: number; source: string; transcript: string; interpretation: string; outcome: string
  steps: { action: string; outcome: string }[]; omitted_steps: number
}
interface TrainingHistory { enabled: boolean; write_error: boolean; rows: TrainingRow[] }
let trainingRows: TrainingRow[] = []
let trainingEnabled = false
async function trainingOperation(change?: () => Promise<void>) {
  const toggle = input('training-on')
  toggle.disabled = button('training-clear').disabled = button('training-export').disabled =
    button('training-refresh').disabled = true
  try {
    await change?.()
    const data = await invoke<TrainingHistory>('training_history')
    trainingEnabled = toggle.checked = data.enabled
    trainingRows = data.rows
    const entries = trainingRows.map(row => {
      const item = document.createElement('li')
      const heading = document.createElement('strong')
      heading.textContent = row.transcript || '(No transcript)'
      const details = document.createElement('p')
      details.textContent = [new Date(row.time_ms).toLocaleString(), row.source, row.interpretation, row.outcome].join(' · ')
      item.append(heading, details)
      if (row.steps.length) {
        const steps = document.createElement('p')
        steps.textContent = row.steps.map(step => `${step.action} (${step.outcome})`).join(' · ')
        if (row.omitted_steps) steps.append(` · ${row.omitted_steps} more`)
        item.append(steps)
      }
      return item
    })
    $('training-rows').replaceChildren(...entries)
    text('training-status', data.write_error ? 'Some turns could not be saved.' :
      trainingRows.length ? `Showing ${trainingRows.length} recent turns.` : 'No recorded turns.')
    button('training-export').disabled = !trainingRows.length
    button('training-clear').disabled = !trainingRows.length && !data.write_error
  } catch (error) {
    toggle.checked = trainingEnabled
    text('training-status', String(error))
  } finally {
    toggle.disabled = button('training-refresh').disabled = false
  }
}
$('training-open').onclick = () => {
  dialog('training').showModal()
  void trainingOperation()
}
$('training-refresh').onclick = () => void trainingOperation()
$('training-on').onchange = () => {
  const enabled = input('training-on').checked
  void trainingOperation(() => invoke('training_enable', { enabled }))
}
$('training-clear').onclick = () => {
  if (window.confirm('Delete all local training history?')) {
    void trainingOperation(() => invoke('training_clear'))
  }
}
$('training-export').onclick = () => {
  const url = URL.createObjectURL(new Blob([JSON.stringify(trainingRows, null, 2)], { type: 'application/json' }))
  const link = document.createElement('a')
  link.href = url
  link.download = 'powerdive-training.json'
  link.click()
  window.setTimeout(() => URL.revokeObjectURL(url), 1000)
}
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
