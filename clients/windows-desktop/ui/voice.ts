import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

interface Model { id: string; bytes: number; installed: boolean }
interface Catalog { runtime: boolean; models: Model[]; devices: { id: string; name: string }[] }
interface Progress { phase?: 'recording' | 'transcribing'; progress?: number }
type Action = 'catalog' | 'install' | 'remove' | 'dictate'

const byId = <T extends HTMLElement = HTMLButtonElement>(id: string) => document.getElementById(id) as T

export async function wireSpeech(onDraft: (value: string) => void) {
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
  let catalog: Catalog | undefined
  let action: Action | undefined
  let discarded = false
  let removing = false
  let held = false
  let timer: number | undefined

  function configure() {
    const model = catalog?.models.find(m => m.id === models.value)
    const size = model ? Math.ceil(model.bytes / 1e6) + ' MB' : ''
    remove.hidden = !model?.installed
    remove.textContent = 'Remove model'
    removing = false
    record.hidden = !!action || !model?.installed
    record.disabled = !catalog?.runtime || !devices.value || !model?.installed || !!action
    install.hidden = !!action || !model || model.installed || !catalog?.runtime
    install.textContent = 'Download ' + size
    finish.hidden = true
    progress.hidden = true
    choices.disabled = !!action
    byId('model-status').textContent = !model ? '' : model.installed ? 'Installed on this PC • ' + size
      : 'Downloads ' + size + ' from Hugging Face. Freefall checks the model files against pinned hashes.'
    status.textContent = !catalog ? '' : !catalog.runtime ? 'This build needs the local speech runtime.'
      : !devices.value ? 'No input device found. Connect a microphone and refresh.'
      : model?.installed ? 'Ready. Click Start recording or hold Space on that button.' : ''
  }

  function load(data: Catalog) {
    catalog = data
    const mic = devices.value
    const model = models.value
    devices.replaceChildren(...data.devices.map(d => new Option(d.name, d.id)))
    models.replaceChildren(...data.models.map(m => new Option(m.id + (m.installed ? '  ·  Installed' : ''), m.id)))
    if (data.devices.some(d => d.id === mic)) devices.value = mic
    models.value = data.models.find(m => m.id === model)?.id ?? data.models.find(m => m.installed)?.id ?? data.models[0]?.id ?? ''
  }

  async function execute(next: Action) {
    if (action) return
    action = next
    discarded = false
    error.hidden = true
    configure()
    status.textContent = {
      catalog: 'Checking installed models and devices…',
      install: 'Downloading and checking the model…',
      remove: 'Removing this model…',
      dictate: 'Preparing the microphone…',
    }[next]
    let draft = ''
    try {
      const request = next === 'catalog' ? { action }
        : next === 'dictate' ? { action, device: devices.value, model: models.value }
        : { action, model: models.value }
      const result = await invoke<Catalog & { text?: string }>('speech', { request })
      if (discarded) return
      if (next === 'catalog') load(result)
      else if (next === 'dictate') draft = result.text?.trim() ?? ''
      else load(await invoke<Catalog>('speech', { request: { action: 'catalog' } }))
    } catch (reason) {
      if (!discarded) {
        error.hidden = false
        error.textContent = String(reason)
      }
    } finally {
      action = undefined
      held = false
      window.clearInterval(timer)
      cancel.disabled = false
      configure()
      if (discarded || draft) modal.close()
      if (!discarded && draft) onDraft(draft)
    }
  }

  function close() {
    if (!action) { modal.close(); return }
    discarded = true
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
      if (payload.phase === 'recording') void invoke('end_speech', { discard: true })
      return
    }
    if (action === 'install' && payload.progress !== undefined) {
      progress.hidden = false
      progress.value = payload.progress
    }
    if (action !== 'dictate') return
    if (payload.phase === 'recording') {
      const started = performance.now()
      const tick = () => { status.textContent = 'Recording • ' + Math.min(30, Math.floor((performance.now() - started) / 1000)) + ' / 30 s' }
      timer = window.setInterval(tick, 1000)
      tick()
      finish.hidden = finish.disabled = false
      if (!held) finish.focus()
    }
    if (payload.phase === 'transcribing') {
      window.clearInterval(timer)
      finish.hidden = true
      status.textContent = 'Transcribing on this PC…'
    }
  })

  byId('voice').onclick = () => { modal.showModal(); void execute('catalog') }
  modal.oncancel = e => { e.preventDefault(); close() }
  cancel.onclick = byId('voice-close').onclick = close
  byId('scan').onclick = () => void execute('catalog')
  models.onchange = devices.onchange = configure
  install.onclick = () => void execute('install')
  remove.onclick = () => {
    if (removing) { void execute('remove'); return }
    removing = true
    remove.textContent = 'Confirm removal'
    status.textContent = 'Remove ' + models.value + ' from this PC? Other Freefall clients may also use it.'
  }
  record.onclick = () => void execute('dictate')
  record.onkeydown = event => {
    if (event.code !== 'Space' || event.repeat) return
    event.preventDefault()
    held = true
    void execute('dictate')
  }
  window.addEventListener('keyup', event => {
    if (held && event.code === 'Space') {
      event.preventDefault()
      held = false
      if (finish.hidden) close()
      else transcribe()
    }
  })
  finish.onclick = transcribe
}
