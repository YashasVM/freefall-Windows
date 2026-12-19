import { invoke } from '@tauri-apps/api/core'

type Page = 'history' | 'routines' | 'notes' | 'memory'
interface Step { action: string; role?: string; label?: string; word?: number }
export interface Plan { request: string; target: string; steps: Step[] }
export interface Routine { name: string; plan: Plan }
export interface Privacy { history: boolean; recent: boolean; memory: boolean; notes: boolean }
interface Entry {
  id: number; text: string; created: number; status: string; mode: string; scope: string
  provider: string; actions: number; failed: number; demo: boolean; routine: boolean
}
interface Context {
  privacy: () => Privacy
  choices: () => { id: string; name: string; pid: number }[]
  target: () => string
  draft: (text: string, demo: boolean) => void
  replay: (name: string, target: string, mode: string) => Promise<void>
}

const el = <T extends HTMLElement = HTMLElement>(id: string) => document.getElementById(id) as T
const button = (id: string) => el<HTMLButtonElement>(id)
const input = (id: string) => el<HTMLInputElement>(id)
const dialog = (id: string) => el<HTMLDialogElement>(id)
const content = el<HTMLFieldSetElement>('library-content')
const items = el('library-items')
const modal = dialog('collection')
const pages = [...modal.querySelectorAll<HTMLButtonElement>('[data-page]')]
const memory = el<HTMLTextAreaElement>('memory-text')

export function service<T>(action: string, params = {}) {
  return invoke<T>('library', { request: { action, ...params } })
}

function node<K extends keyof HTMLElementTagNameMap>(tag: K, text: string) {
  const value = document.createElement(tag)
  value.textContent = text
  return value
}

function control(label: string, click: () => void) {
  const value = node('button', label)
  value.type = 'button'
  value.onclick = click
  return value
}

export function steps(id: string, plan?: Plan) {
  const list = el(id)
  list.hidden = !plan
  list.replaceChildren()
  if (!plan || !Array.isArray(plan.steps)) return
  for (const step of plan.steps) {
    if (!step || (step.action !== 'plan' && (!step.label || !step.role))
      || (step.action === 'type' && !plan.request?.split(/\s+/)[(step.word ?? 1) - 1])) {
      list.append(node('li', 'This step is unavailable. Review the routine before running it.'))
      break
    }
    const action = step.action === 'type' ? 'Type “' + plan.request.split(/\s+/)[(step.word ?? 1) - 1] + '” in'
      : step.action === 'focus' ? 'Focus' : 'Press'
    list.append(node('li', step.action === 'plan' ? 'Ask the planner to finish the request.'
      : action + ' ' + step.label + ' (' + step.role + ')'))
    if (step.action === 'plan') break
  }
}

function remove(detail: string, action: () => void) {
  const confirm = dialog('remove')
  el('remove-detail').textContent = detail + ' This cannot be undone.'
  button('keep').onclick = () => confirm.close()
  button('erase').onclick = () => { confirm.close(); action() }
  confirm.onclose = () => {
    el('remove-detail').textContent = ''
    button('erase').onclick = null
  }
  confirm.showModal()
  button('keep').focus()
}

export function wireLibrary(ctx: Context) {
  let page: Page = 'history'
  let running = false
  const error = (message: unknown = '') => {
    el('library-error').textContent = String(message)
    el('library-error').hidden = !message
    if (message) el('library-error').scrollIntoView?.({ block: 'nearest' })
  }
  const status = (message: string) => { el('library-status').textContent = message }
  const lock = (busy: boolean) => {
    running = content.disabled = button('library-close').disabled = busy
    for (const tab of pages) tab.disabled = busy
    content.setAttribute('aria-busy', String(busy))
  }
  const card = (title: string, description: string, ...controls: HTMLElement[]) => {
    const article = node('article', '')
    const actions = node('div', '')
    actions.className = 'actions'
    actions.append(...controls)
    article.append(node('h3', title), node('p', description), actions)
    items.append(article)
    return article
  }

  function edit(plan: Plan, source: { name: string } | { run: number }) {
    const editor = dialog('routine-edit')
    const editing = 'name' in source
    const name = input('routine-name')
    const goal = input('routine-goal')
    const form = el<HTMLFormElement>('routine-form')
    const warning = el('routine-error')
    const save = button('routine-submit')
    warning.hidden = true
    el('routine-heading').textContent = editing ? 'Edit routine' : 'Save routine'
    el('routine-target').textContent = plan.target
    name.value = editing ? source.name : ''
    goal.value = plan.request
    goal.readOnly = !editing
    steps('routine-steps', plan)
    el('routine-warning').textContent = editing
      ? 'Changing the request discards all recorded steps. The planner will work from the new request.'
      : 'Stores the request, app and steps on this PC. A planner can take over if a control moves or cannot be matched.'
    button('routine-cancel').onclick = () => editor.close()
    editor.oncancel = event => { if (save.disabled) event.preventDefault() }
    editor.onclose = () => {
      if (editor.open) return
      name.value = goal.value = ''
      el('routine-target').textContent = ''
      steps('routine-steps')
      form.onsubmit = null
    }
    form.onsubmit = async event => {
      event.preventDefault()
      if (save.disabled) return
      name.disabled = goal.disabled = save.disabled = button('routine-cancel').disabled = true
      try {
        const rows = editing
          ? await service<Routine[]>('editRoutine', { ...source, new_name: name.value, goal: goal.value.trim() })
          : await service<Routine[]>('saveRoutine', { ...source, name: name.value })
        editor.close()
        if (!modal.open) open('routines', rows)
        else render(rows)
        status('Routine saved on this PC.')
      } catch (e) {
        warning.hidden = false
        warning.textContent = String(e)
      } finally { name.disabled = goal.disabled = save.disabled = button('routine-cancel').disabled = false }
    }
    editor.showModal()
    name.focus()
  }

  function routine(row: Routine) {
    const { plan, name } = row
    const app = node('select', '')
    app.setAttribute('aria-label', 'Choose an instance of ' + plan.target)
    const matches = ctx.choices().filter(choice => choice.name === plan.target)
    app.add(new Option(matches.length ? 'Select an app instance' : 'Open the app and refresh the picker', ''))
    for (const choice of matches) app.add(new Option(choice.name + ' · PID ' + choice.pid, choice.id))
    if (matches.some(c => c.id === ctx.target())) app.value = ctx.target()
    const mode = node('select', '')
    mode.setAttribute('aria-label', 'Mode for ' + name)
    for (const [label, value] of [['Dry run', 'dry-run'], ['Background', 'background'], ['Drive', 'drive']]) {
      mode.add(new Option(label, value))
    }
    const replay = control('Review routine', async () => {
      lock(true)
      error()
      try {
        await ctx.replay(name, app.value, mode.value)
      } catch (e) { error(e) }
      finally { lock(false) }
    })
    replay.disabled = !app.value
    app.onchange = () => { replay.disabled = !app.value }
    const removeRoutine = () => remove('Delete “' + name + '”?', () => void load('deleteRoutine', { name }))
    card(name, plan.target + ' · ' + plan.request, app, mode, replay,
      control('Edit', () => edit(plan, { name })), control('Delete', removeRoutine))
  }

  function render(data: unknown) {
    items.replaceChildren()
    const clear = button('library-clear')
    clear.hidden = false
    const clearAll = (description: string, action: string, params = {}) => {
      clear.textContent = description
      clear.onclick = () => remove(description + '?', () => void load(action, params))
    }
    if (page === 'history') {
      clearAll('Delete all history', 'clearHistory')
      for (const entry of data as Entry[]) {
        const use = entry.routine ? control('View routines', () => open('routines'))
          : control('Use as draft', () => { modal.close(); ctx.draft(entry.text, entry.demo) })
        const date = new Date(entry.created * 1000).toLocaleString()
        const details = [date, entry.scope, entry.mode, entry.provider, entry.status,
          entry.actions + ' results', entry.failed + ' failed'].join(' · ')
        card(entry.text, details, use, control('Delete', () =>
          remove('Delete this request from history?', () => void load('deleteHistory', { id: entry.id }))))
      }
    } else if (page === 'routines') {
      clearAll('Delete all routines', 'clearRoutines')
      for (const row of data as Routine[]) routine(row)
    } else if (page === 'notes') {
      clearAll('Delete notes for every app', 'clearNotes')
      for (const [app, lines] of Object.entries(data as Record<string, string[]>)) {
        card(app, lines.join('\n'), control('Add note', () => {
          input('note-app').value = app
          input('note-line').focus()
        }), control('Delete these notes', () => remove('Delete all notes for ' + app + '?',
          () => void load('removeNotes', { app }))))
      }
    } else {
      memory.value = data as string
      clearAll('Delete saved preferences', 'saveMemory', { text: '' })
      clear.hidden = !memory.value
      return
    }
    if (!items.children.length) {
      clear.hidden = true
      items.append(node('p', page === 'history' ? 'No saved tasks.' : page === 'notes'
        ? 'No saved app notes.' : 'No routines yet. Save one from an eligible completed app task.'))
    }
  }

  async function load(action: string, params = {}) {
    if (running) return
    lock(true)
    error()
    status('Loading…')
    try {
      const data = await service(action, params)
      render(data)
      if (action === 'addNote') input('note-line').value = ''
      status(action === page ? '' : 'Library updated.')
    } catch (e) { status(''); error(e) }
    finally {
      lock(false)
      if (modal.open && action === page) pages.find(tab => tab.dataset.page === page)?.focus()
    }
  }

  function open(next: Page, rows?: Routine[]) {
    if (running) return
    page = next
    const privacy = ctx.privacy()
    const hints = {
      history: (privacy.history ? 'History is on.' : 'History is off. Enable it in Settings.') +
        ' Entries stay on this PC unless you share recent requests. Reusing one opens a draft.',
      routines: 'Choose the original app here or type “Run” and a routine name in your request. Review every run. The planner may take over if the screen changes.',
      memory: (privacy.memory ? 'Sharing is on.' : 'Sharing is off. Enable it in Settings.') +
        ' These preferences can go to your planner across apps. Avoid secrets.',
      notes: (privacy.notes ? 'Sharing is on.' : 'Sharing is off. Enable it in Settings.') +
        ' Notes are shared with the Powerdive CLI. Match app names exactly. Avoid secrets.'
    }
    for (const tab of pages) tab.setAttribute('aria-pressed', String(tab.dataset.page === page))
    el('library-hint').textContent = hints[page]
    el('note-form').hidden = page !== 'notes'
    el('memory-form').hidden = page !== 'memory'
    button('library-clear').hidden = true
    items.replaceChildren()
    memory.value = input('note-line').value = ''
    input('note-app').value = ctx.choices().find(c => c.id === ctx.target())?.name ?? ''
    el('app-list').replaceChildren(...[...new Set(ctx.choices().map(c => c.name))].map(s => new Option(s, s)))
    if (!modal.open) modal.showModal()
    if (rows) render(rows)
    else void load(page)
  }

  button('library').onclick = () => open('history')
  button('library-close').onclick = () => modal.close()
  modal.oncancel = event => { if (running) event.preventDefault() }
  modal.onclose = () => {
    if (modal.open) return
    items.replaceChildren()
    memory.value = input('note-line').value = input('note-app').value = ''
    error()
    status('')
  }
  for (const tab of pages) tab.onclick = () => open(tab.dataset.page as Page)
  el('note-form').onsubmit = event => {
    event.preventDefault()
    void load('addNote', { app: input('note-app').value, line: input('note-line').value })
  }
  el('memory-form').onsubmit = event => {
    event.preventDefault()
    if (!memory.value.trim()) {
      if (!button('library-clear').hidden) button('library-clear').click()
      return
    }
    void load('saveMemory', { text: memory.value })
  }
  return {
    editCandidate: (run: number, plan: Plan) => edit(plan, { run }),
    openRoutines: () => open('routines'),
  }
}
