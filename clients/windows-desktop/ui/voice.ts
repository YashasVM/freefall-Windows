import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

interface Model { id: string; bytes: number; installed: boolean; languages?: string[] }
interface Preferences { device: string; model: string; language: string; spoken: boolean; hotkey: boolean }
interface Catalog { runtime: boolean; runtimeError?: string; models: Model[]; devices: { id: string; name: string }[] }
interface Progress { phase?: 'starting' | 'recording' | 'transcribing'; progress?: number; partial?: string }
type Action = 'catalog' | 'install' | 'remove' | 'dictate'

const byId = <T extends HTMLElement = HTMLButtonElement>(id: string) => document.getElementById(id) as T

const CODEX = 'codex:dictation'

export async function wireSpeech(onDraft: (value: string) => void, onModel: (id: string) => void = () => {}) {
  const modal = byId<HTMLDialogElement>('speech')
  const devices = byId<HTMLSelectElement>('microphone')
  const models = byId<HTMLSelectElement>('speech-model')
  const status = byId('voice-status')
  const progress = byId<HTMLProgressElement>('download-progress')
  const error = byId('voice-error')
  const record = byId('record')
  const finish = byId('finish')
  const remove = byId('uninstall')
  const install = byId('install')
  const cancel = byId('voice-cancel')
  const choices = byId<HTMLFieldSetElement>('voice-choices')
  models.insertAdjacentHTML('afterend', `
    <label for="speech-language">Dictation language</label>
    <select id="speech-language"></select>`)
  choices.insertAdjacentHTML('beforeend', `
    <label class="row"><span>Read replies aloud with Windows</span><input id="spoken" type="checkbox"></label>
    <p class="hint">Uses your default voice and speakers. People nearby can hear your replies.</p>
    <label class="row"><span>Hold Ctrl+Shift+Space from any app</span><input id="voice-hotkey" type="checkbox"></label>
    <p class="hint">Brings Powerdive forward and records while held. Uses the saved microphone, model and language.</p>
    <button class="quiet" id="save-voice" type="button">Save voice preferences</button>`)
  status.insertAdjacentHTML('afterend', '<blockquote id="voice-preview" aria-label="Provisional transcript" hidden></blockquote>')
  byId('activity').insertAdjacentHTML('beforebegin', `
    <button id="silence" class="quiet" type="button" hidden>Stop speaking</button>
    <p id="playback-error" role="alert" hidden></p>`)
  const languages = byId<HTMLSelectElement>('speech-language')
  const spoken = byId<HTMLInputElement>('spoken')
  const hotkey = byId<HTMLInputElement>('voice-hotkey')
  const save = byId('save-voice')
  const silence = byId('silence')
  const preview = byId('voice-preview')
  const playbackError = byId('playback-error')
  let saved: Preferences = { device: '', model: '', language: '', spoken: false, hotkey: false }
  let warning = ''
  let catalog: Catalog | undefined
  let action: Action | undefined
  let discarded = false
  let removing = false
  let hold: 'space' | 'global' | undefined
  let phase: Progress['phase']
  let saving = false
  let cloud = false
  let timer: number | undefined

  function configure() {
    const model = catalog?.models.find(m => m.id === models.value)
    const remote = model?.id === CODEX
    const runtime = remote || catalog?.runtime
    const size = model ? Math.ceil(model.bytes / 1e6) + ' MB' : ''
    remove.hidden = remote || !model?.installed
    remove.textContent = 'Remove model'
    removing = false
    record.hidden = !!action || !model?.installed
    record.disabled = !runtime || !devices.value || !model?.installed || !!action || saving
    install.disabled = saving
    install.hidden = !!action || !model || model.installed || !catalog?.runtime
    install.textContent = 'Download ' + size
    finish.hidden = true
    progress.hidden = true
    choices.disabled = !!action || saving
    choices.hidden = action === 'dictate'
    save.disabled = saving
    cancel.disabled = saving
    byId('voice-close').disabled = saving
    byId('model-status').textContent = remote
      ? 'OpenAI receives each speech clip after a pause or when you finish recording. Uses your Codex sign-in. No model download or API key needed.'
      : !model ? '' : model.installed ? 'Installed on this PC • ' + size
      : 'Downloads ' + size + ' from Hugging Face. Powerdive checks the model files against pinned hashes.'
    status.textContent = !catalog ? '' : !runtime
      ? catalog.runtimeError === 'python' ? 'Local speech requires Python 3.12 or 3.13.'
        : 'Dictation requires the local-stt extra in Powerdive’s Python environment. You can still use spoken replies.'
      : !devices.value ? 'No input device found. Connect a microphone and refresh.'
      : model?.installed ? 'Ready. Click Start recording or hold Space on that button.' : ''
  }

  function selectLanguage(language: string) {
    const codes = catalog?.models.find(m => m.id === models.value)?.languages ?? []
    const names = new Intl.DisplayNames(['en'], { type: 'language' })
    languages.replaceChildren(new Option(codes.length ? 'Windows preference or model default' : 'Automatic', ''),
      ...codes.map(code => new Option(names.of(code) ?? code, code)))
    languages.value = codes.includes(language) ? language : ''
    languages.disabled = !codes.length
  }

  function load(data: Catalog, reset = false) {
    data = { ...data, models: [{ id: CODEX, bytes: 0, installed: true }, ...data.models] }
    catalog = data
    const mic = reset ? saved.device : devices.value || saved.device
    const model = reset ? saved.model : models.value
    const language = reset ? saved.language : languages.value
    devices.replaceChildren(...data.devices.map(d => new Option(d.name, d.id)))
    models.replaceChildren(...data.models.map(m => new Option(m.id === CODEX ? 'OpenAI dictation · Codex' : (m.id === 'parakeet:unified-en' ? 'Parakeet Unified · English (T3 Code)' : m.id) + (m.installed ? '  ·  Installed' : ''), m.id)))
    if (mic && !data.devices.some(d => d.id === mic)) {
      const missing = new Option('Microphone disconnected • select another', '')
      missing.disabled = true
      devices.add(missing, 0)
      devices.value = ''
    } else if (mic) devices.value = mic
    models.value = data.models.find(m => m.id === model)?.id
      ?? data.models.find(m => m.installed && m.id === 'parakeet:unified-en')?.id
      ?? data.models.find(m => m.installed && m.id !== CODEX)?.id ?? data.models[0]?.id ?? ''
    selectLanguage(language)
  }

  function showError(reason: unknown) {
    error.hidden = false
    error.textContent = String(reason)
  }

  function selection() {
    return { device: devices.value, model: models.value, language: languages.value }
  }

  async function savePreferences() {
    if (saving || action) return
    if (hotkey.checked && record.disabled) {
      showError('To enable the shortcut, select a connected microphone and an installed model with the speech runtime.')
      return
    }
    const input = catalog ? selection() : saved
    const prefs = { ...input, spoken: spoken.checked, hotkey: hotkey.checked }
    saving = true
    configure()
    error.hidden = true
    try {
      await invoke('save_preferences', { prefs })
      saved = prefs
      onModel(saved.model)
      warning = ''
    } catch (reason) { showError(reason) }
    finally {
      saving = false
      configure()
      if (error.hidden) status.textContent = 'Voice preferences saved on this PC.'
    }
  }

  async function execute(next: Action, reset = false, press?: number) {
    if (action || saving) return
    action = next
    discarded = false
    phase = undefined
    preview.hidden = true
    preview.textContent = ''
    error.hidden = true
    configure()
    status.textContent = {
      catalog: 'Checking installed models and devices…',
      install: 'Downloading and checking the model…',
      remove: 'Removing this model…',
      dictate: 'Preparing the microphone…',
    }[next]
    let draft = ''
    let refreshing = next === 'catalog'
    try {
      const { device, model, language } = press ? saved : selection()
      if (next === 'dictate') {
        cloud = model === CODEX
        byId('voice-notice').textContent = cloud
          ? 'OpenAI dictation · Audio goes to OpenAI through your Codex sign-in when recording ends.'
          : 'On-device dictation · Audio stays on this PC.'
      }
      const request = next === 'catalog' ? { action }
        : next === 'dictate' ? { action, device, model, ...(language && { language }),
          ...(press && { press }), ...(hold === 'space' && { space: true }) }
        : { action, model: models.value }
      const result = await invoke<Catalog & { text?: string }>('speech', { request })
      if (discarded) return
      if (next === 'catalog') {
        load(result, reset || !catalog)
        if (warning) showError(warning)
      }
      else if (next === 'dictate') draft = result.text?.trim() ?? ''
      else {
        refreshing = true
        const refreshed = await invoke<Catalog>('speech', { request: { action: 'catalog' } })
        if (!discarded) load(refreshed)
      }
    } catch (reason) {
      if (refreshing) {
        catalog = undefined
        devices.replaceChildren()
        models.replaceChildren()
        languages.replaceChildren()
      }
      if (String(reason) === 'Voice operation cancelled.') discarded = true
      if (!discarded) showError(reason)
    } finally {
      action = undefined
      hold = undefined
      phase = undefined
      preview.hidden = true
      preview.textContent = ''
      window.clearInterval(timer)
      cancel.disabled = false
      configure()
      if (discarded || draft) modal.close()
      if (!discarded && draft) onDraft(draft)
    }
  }

  function close() {
    if (saving) return
    if (!action) { modal.close(); return }
    discarded = true
    window.clearInterval(timer)
    preview.hidden = true
    preview.textContent = ''
    cancel.disabled = true
    status.textContent = 'Cancelling…'
    void invoke('end_speech', { discard: true }).catch(() => { cancel.disabled = false })
  }

  function transcribe() {
    if (action !== 'dictate') return
    finish.disabled = true
    void invoke('end_speech', { discard: false }).catch(() => { finish.disabled = false })
  }

  await listen<Progress>('speech-progress', ({ payload }) => {
    if (!action) return
    if (discarded) {
      if (payload.phase === 'recording' || payload.phase === 'starting') {
        void invoke('end_speech', { discard: true }).catch(() => { cancel.disabled = false })
      }
      return
    }
    if (action === 'install' && payload.progress !== undefined) {
      progress.hidden = false
      progress.value = payload.progress
    }
    if (action !== 'dictate') return
    if (phase === 'recording' && payload.partial) {
      preview.hidden = false
      preview.textContent = 'Preview · ' + payload.partial
    }
    if (payload.phase === 'recording') {
      phase = payload.phase
      const started = performance.now()
      const tick = () => { status.textContent = (hold ? 'Release to transcribe • ' : 'Recording • ') + Math.min(120, Math.floor((performance.now() - started) / 1000)) + ' / 120 s' }
      timer = window.setInterval(tick, 1000)
      tick()
      finish.hidden = finish.disabled = false
      if (!hold) finish.focus()
    }
    if (payload.phase === 'transcribing') {
      phase = payload.phase
      window.clearInterval(timer)
      finish.hidden = true
      status.textContent = cloud ? 'Transcribing with OpenAI…' : 'Transcribing on this PC…'
    }
  })

  await listen<string>('playback', ({ payload }) => {
    silence.hidden = payload !== 'speaking'
    playbackError.hidden = payload === 'speaking' || payload === 'idle'
    playbackError.textContent = playbackError.hidden ? '' : payload
  })
  silence.onclick = () => { void invoke('silence').catch(reason => {
    playbackError.hidden = false
    playbackError.textContent = String(reason)
  }) }

  try {
    const prefs = await invoke<{ saved: Preferences; warning?: string }>('preferences')
    saved = prefs.saved
    onModel(saved.model)
    warning = prefs.warning ?? ''
  } catch { warning = 'Could not load voice preferences. The shortcut is unavailable.' }

  function open() {
    byId('voice-notice').textContent = 'Quick commands can run immediately. Other requests become editable drafts. Losing focus cancels recording.'
    spoken.checked = saved.spoken
    hotkey.checked = saved.hotkey
    if (!modal.open) modal.showModal()
  }

  await listen<number>('push-to-talk', ({ payload }) => {
    if (!saved.hotkey || !payload || action || saving || byId('compose').disabled) return
    if (modal.open) {
      if (!hotkey.checked || record.disabled || devices.value !== saved.device || models.value !== saved.model
          || languages.value !== saved.language) {
        showError('Save your voice preferences or close this dialog before using the shortcut.')
        return
      }
    } else {
      if (document.querySelector('dialog[open]')) return
      open()
    }
    hold = 'global'
    void execute('dictate', false, payload)
  })

  byId('voice').onclick = () => {
    if (!silence.hidden) silence.click()
    open()
    void execute('catalog', true)
  }
  save.onclick = () => void savePreferences()
  modal.oncancel = e => { e.preventDefault(); close() }
  cancel.onclick = byId('voice-close').onclick = close
  byId('scan').onclick = () => void execute('catalog')
  models.onchange = () => { selectLanguage(models.value === saved.model ? saved.language : ''); configure() }
  languages.onchange = devices.onchange = configure
  install.onclick = () => void execute('install')
  remove.onclick = () => {
    if (removing) { void execute('remove'); return }
    removing = true
    remove.textContent = 'Confirm removal'
    status.textContent = 'Remove ' + models.value + ' from this PC? Other Powerdive clients may also use it.'
  }
  record.onclick = () => void execute('dictate')
  record.onkeydown = event => {
    if (event.code !== 'Space') return
    event.preventDefault()
    if (event.repeat || event.ctrlKey || event.altKey || event.metaKey || action || record.disabled) return
    hold = 'space'
    void execute('dictate')
  }
  window.addEventListener('keyup', event => {
    if (hold === 'space' && event.code === 'Space') {
      event.preventDefault()
      if (phase === 'recording') transcribe()
      else if (!phase && !discarded) close()
    }
  })
  finish.onclick = transcribe
}
