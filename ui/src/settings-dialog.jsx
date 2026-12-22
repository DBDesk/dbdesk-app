import React, { useEffect, useRef, useState } from 'react'

import { relaunch } from '@tauri-apps/plugin-process'
import { Badge, Button, Codicon, Input, cn, rest } from './sdk-shim.jsx'
import { isMacOS, sendNativeNotification } from './notify.js'
import { chord } from './platform.js'
import { useDialogFocus } from './dialog-focus.js'
import { HOMEPAGE_URL, REPO_URL, openExternal } from './open-link.js'
import { autoUpdateEnabled, checkOnce, downloadOnce, setAutoUpdateEnabled, subscribeUpdate } from './updates.js'
import { uiGet, uiSet } from './plugin.js'

const SETTINGS_PAGES = [
  {
    id: 'general',
    label: 'General',
    icon: 'settings-gear',
    group: 'Preferences',
    description: 'Version, home page and how long a query may run.',
    keywords: 'version home page app query timeout seconds'
  },
  {
    id: 'appearance',
    label: 'Appearance',
    icon: 'symbol-color',
    group: 'Preferences',
    description: 'Theme and how DB Desk looks.',
    keywords: 'theme dark light system appearance'
  },
  {
    id: 'notifications',
    label: 'Notifications',
    icon: 'bell',
    group: 'Preferences',
    description: 'Approval requests, production writes and delivery diagnostics.',
    keywords: 'native alerts permission script editor fallback diagnostics'
  },
  {
    id: 'updates',
    label: 'Updates',
    icon: 'cloud-download',
    group: 'Preferences',
    description: 'Signed builds, automatic installs and release notes.',
    keywords: 'update automatic release install download version'
  },
  {
    id: 'ai',
    label: 'AI provider',
    icon: 'sparkle',
    group: 'AI & agents',
    description: 'The model that writes SQL and completes queries.',
    keywords: 'openai ollama model api key base url autocomplete provider'
  },
  {
    id: 'mcp',
    label: 'MCP server',
    icon: 'server-process',
    group: 'AI & agents',
    description: 'Let Claude Desktop, Cursor or Hermes drive DB Desk.',
    keywords: 'mcp agent claude cursor token endpoint stdio http writes'
  },
  {
    id: 'backup',
    label: 'Backup & restore',
    icon: 'archive',
    group: 'Data',
    description: 'Move connections, views and saved queries between Macs.',
    keywords: 'backup restore export import migration passphrase password bundle'
  },
  {
    id: 'data',
    label: 'Data',
    icon: 'database',
    group: 'Data',
    description: 'Where DB Desk keeps its encrypted data on this Mac.',
    keywords: 'path home application data connections audit tokens folder'
  },
  {
    id: 'about',
    label: 'About',
    icon: 'info',
    group: 'About',
    description: 'Version, license and links.',
    keywords: 'version license github homepage about dbdesk'
  }
]

function Section({ title, children }) {
  return (
    <section className="flex flex-col gap-2.5">
      <h3 className="text-[13px] font-semibold">{title}</h3>
      <div className="overflow-hidden rounded-[8px] border border-(--ui-stroke-secondary) bg-background">
        {children}
      </div>
    </section>
  )
}

function Row({ label, hint, children }) {
  return (
    <div className="flex flex-wrap items-start gap-x-6 gap-y-2 border-b border-(--ui-stroke-secondary) px-4 py-3.5 last:border-b-0">
      <div className="min-w-0 flex-1 basis-[220px]">
        <div className="text-[14px] leading-5 font-medium sm:text-[12.5px] sm:leading-4">{label}</div>
        {hint ? (
          <div className="mt-1 text-[12.5px] leading-4 text-(--ui-text-tertiary) sm:text-[11px]">{hint}</div>
        ) : null}
      </div>
      <div className="flex max-w-full flex-wrap items-center justify-end gap-2 max-sm:w-full max-sm:justify-start">{children}</div>
    </div>
  )
}

function Block({ children, className }) {
  return (
    <div
      className={cn(
        'border-b border-(--ui-stroke-secondary) px-4 py-3.5 last:border-b-0',
        className
      )}
    >
      {children}
    </div>
  )
}

export default function SettingsDialog({ open, onClose, version }) {
  const panelRef = useRef(null)
  useDialogFocus(panelRef, { active: Boolean(open) })
  const [config, setConfig] = useState(null)
  const [baseUrl, setBaseUrl] = useState('')
  const [model, setModel] = useState('')
  const [apiKey, setApiKey] = useState('')
  const [saving, setSaving] = useState(false)
  const [aiMessage, setAiMessage] = useState('')
  const [models, setModels] = useState([])
  const [detecting, setDetecting] = useState(false)
  const [aiComplete, setAiComplete] = useState(true)
  const [customModel, setCustomModel] = useState(false)
  const [update, setUpdate] = useState(null)
  const [updateState, setUpdateState] = useState('')
  const [checking, setChecking] = useState(false)
  const [autoUpdate, setAutoUpdate] = useState(() => autoUpdateEnabled())
  const [notifyEnabled, setNotifyEnabled] = useState(true)
  const [queryTimeout, setQueryTimeout] = useState(30)
  const [appearance, setAppearance] = useState('system')
  const [backupOpen, setBackupOpen] = useState(false)
  const [backupSecrets, setBackupSecrets] = useState(false)
  const [backupPass, setBackupPass] = useState('')
  const [backupBusy, setBackupBusy] = useState(false)
  const [backupMessage, setBackupMessage] = useState('')
  const [restoreOpen, setRestoreOpen] = useState(false)
  const [restoreBundle, setRestoreBundle] = useState('')
  const [restoreName, setRestoreName] = useState('')
  const [restorePass, setRestorePass] = useState('')
  const [restorePreview, setRestorePreview] = useState(null)
  const [restoreBusy, setRestoreBusy] = useState(false)
  const [restoreMessage, setRestoreMessage] = useState('')
  const [notifyState, setNotifyState] = useState('')
  const [home, setHome] = useState('')
  const [mcp, setMcp] = useState(null)
  const [mcpBusy, setMcpBusy] = useState(false)
  const [mcpMessage, setMcpMessage] = useState('')
  const [mcpReveal, setMcpReveal] = useState(false)
  const [notifyDiag, setNotifyDiag] = useState(null)
  const [diagBusy, setDiagBusy] = useState(false)
  const [page, setPage] = useState('general')
  const [search, setSearch] = useState('')
  const [filterApply, setFilterApply] = useState(() => {
    try {
      return uiGet('dbdesk.filterApply') === 'all' ? 'all' : 'one'
    } catch {
      return 'one'
    }
  })

  useEffect(() => {
    if (!open) return
    setPage('general')
    setSearch('')
    try {
      setFilterApply(uiGet('dbdesk.filterApply') === 'all' ? 'all' : 'one')
    } catch {
      setFilterApply('one')
    }
    setAiMessage('')
    setModels([])
    setCustomModel(false)
    setUpdateState('')
    setNotifyState('')
    setMcpMessage('')
    setMcpReveal(false)
    setNotifyDiag(null)
    rest('/prefs')
      .then((value) => {
        setNotifyEnabled(Boolean(value.notifications))
        setAppearance(value.appearance || 'system')
        setQueryTimeout(Number.isFinite(value.query_timeout) ? value.query_timeout : 30)
      })
      .catch(() => setNotifyEnabled(true))
    rest('/ai/config')
      .then((value) => {
        setConfig(value)
        setBaseUrl(value.base_url || '')
        setModel(value.model || '')
        setAiComplete(Boolean(value.ai_complete))
      })
      .catch(() => {})
    fetch('/health')
      .then((response) => response.json())
      .then((value) => setHome(value.home || ''))
      .catch(() => {})
    rest('/mcp/status')
      .then(setMcp)
      .catch(() => setMcp(null))
  }, [open])

  useEffect(() => {
    if (!open) return
    const handler = (event) => {
      if (event.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [open, onClose])

  if (!open) return null

  const saveAi = async () => {
    setSaving(true)
    setAiMessage('')
    try {
      const value = await rest('/ai/config', {
        method: 'POST',
        body: { base_url: baseUrl, model, api_key: apiKey, ai_complete: aiComplete }
      })
      setConfig(value)
      setApiKey('')
      setAiMessage('Saved')
      window.dispatchEvent(new CustomEvent('dbdesk:ai-config'))
    } catch (error) {
      setAiMessage(String(error.message || error))
    } finally {
      setSaving(false)
    }
  }


  const detectModels = async () => {
    setDetecting(true)
    setAiMessage('')
    try {
      const value = await rest('/ai/models', {
        method: 'POST',
        body: { base_url: baseUrl, api_key: apiKey }
      })
      const list = (value && value.models) || []
      setModels(list)
      setCustomModel(list.length === 0)
      if (list.length === 1) setModel(list[0])
      setAiMessage(list.length ? `${list.length} models found` : 'No models returned')
    } catch (error) {
      setAiMessage(String(error.message || error))
    } finally {
      setDetecting(false)
    }
  }

  const copyText = async (value, label) => {
    if (!value) return
    try {
      await navigator.clipboard.writeText(value)
    } catch {
      try {
        const area = document.createElement('textarea')
        area.value = value
        document.body.appendChild(area)
        area.select()
        document.execCommand('copy')
        document.body.removeChild(area)
      } catch {
        setMcpMessage('Clipboard unavailable')
        return
      }
    }
    setMcpMessage(`${label} copied`)
  }

  const updateMcp = async (body) => {
    setMcpBusy(true)
    setMcpMessage('')
    try {
      const value = await rest('/mcp/status', { method: 'POST', body })
      setMcp(value)
      setMcpReveal(false)
      setMcpMessage(value.enabled ? 'MCP server running' : 'MCP server stopped')
    } catch (error) {
      setMcpMessage(String(error.message || error))
    } finally {
      setMcpBusy(false)
    }
  }

  const rotateMcp = async () => {
    setMcpBusy(true)
    setMcpMessage('')
    try {
      const value = await rest('/mcp/token/rotate', { method: 'POST' })
      setMcp(value)
      setMcpReveal(true)
      setMcpMessage('New token generated — reconnect the agent')
    } catch (error) {
      setMcpMessage(String(error.message || error))
    } finally {
      setMcpBusy(false)
    }
  }

  const checkUpdates = async () => {
    setChecking(true)
    setUpdateState('')
    try {
      const found = await checkOnce()
      setUpdate(found || null)
      setUpdateState(found ? `v${found.version} available` : 'Up to date')
    } catch (error) {
      setUpdateState(`Check failed: ${error.message || error}`)
    } finally {
      setChecking(false)
    }
  }

  const installUpdate = async () => {
    if (!update) return
    setUpdateState('Downloading…')
    try {
      // the same download the pill and the list use; this dialog only reads its progress
      const unsubscribe = subscribeUpdate((state) => {
        if (state.percent != null) setUpdateState(`${state.percent}%`)
        if (state.phase === 'ready') setUpdateState('Installing…')
      })
      try {
        await downloadOnce(update)
      } finally {
        unsubscribe()
      }
      setUpdateState('Installed — relaunching…')
      try {
        await relaunch()
      } catch (error) {
        setUpdateState(
          `Installed. Quit and reopen DB Desk (${error.message || error}).`
        )
      }
    } catch (error) {
      setUpdateState(`Update failed: ${error.message || error}`)
    }
  }


  const runNotifyDiagnostics = async () => {
    if (!window.__TAURI_INTERNALS__) {
      setNotifyDiag({ error: 'Diagnostics are available in the desktop app.' })
      return
    }
    setDiagBusy(true)
    try {
      const { invoke } = await import('@tauri-apps/api/core')
      setNotifyDiag(await invoke('notification_diagnostics'))
    } catch (error) {
      setNotifyDiag({ error: String(error) })
    } finally {
      setDiagBusy(false)
    }
  }

  const openNotificationSettings = async () => {
    if (!window.__TAURI_INTERNALS__) {
      setNotifyState('Only available in the desktop app')
      return
    }
    try {
      const { invoke } = await import('@tauri-apps/api/core')
      await invoke('open_notification_settings')
    } catch (error) {
      setNotifyState(String(error.message || error))
    }
  }

  const testNotification = async (fallback = false) => {
    setNotifyState('')
    if (!isMacOS() && !fallback) {
      try {
        const { isPermissionGranted, requestPermission } = await import(
          '@tauri-apps/plugin-notification'
        )
        let granted = await isPermissionGranted()
        if (!granted) granted = (await requestPermission()) === 'granted'
        if (!granted) {
          setNotifyState('Permission denied')
          return
        }
      } catch {
        setNotifyState('Not available')
        return
      }
    }
    const channel = await sendNativeNotification(
      fallback ? 'DB Desk (Script Editor fallback)' : 'DB Desk',
      fallback
        ? 'Fallback delivery works. This banner is posted by Script Editor.'
        : 'Native notifications are working.',
      { fallback }
    )
    if (channel === 'osascript') setNotifyState('Sent as Script Editor')
    else if (channel === 'native') setNotifyState('Sent to Notification Center')
    else setNotifyState('Not available')
  }


  const exportBackup = async () => {
    if (backupSecrets && backupPass.length < 8) {
      setBackupMessage('Passphrase must be at least 8 characters.')
      return
    }
    setBackupBusy(true)
    setBackupMessage('')
    try {
      const result = await rest('/backup/export', {
        method: 'POST',
        body: { include_secrets: backupSecrets, passphrase: backupPass }
      })
      const blob = new Blob([result.bundle], { type: 'application/json' })
      const url = URL.createObjectURL(blob)
      const anchor = document.createElement('a')
      anchor.href = url
      anchor.download = `dbdesk-backup-${new Date().toISOString().slice(0, 10)}.dbdesk`
      document.body.appendChild(anchor)
      anchor.click()
      anchor.remove()
      setTimeout(() => URL.revokeObjectURL(url), 1000)
      setBackupMessage(
        `${result.connections_count} connections, ${result.views_count} views, ${result.queries_count} queries.`
      )
    } catch (error) {
      setBackupMessage(String(error.message || error))
    } finally {
      setBackupBusy(false)
    }
  }

  const pickRestoreFile = async (event) => {
    const file = event.target.files && event.target.files[0]
    if (!file) return
    setRestoreName(file.name)
    setRestoreBundle(await file.text())
    setRestorePreview(null)
    setRestoreMessage('')
  }

  const previewRestore = async () => {
    setRestoreBusy(true)
    setRestoreMessage('')
    try {
      const result = await rest('/backup/import', {
        method: 'POST',
        body: { bundle: restoreBundle, passphrase: restorePass, preview: true }
      })
      setRestorePreview(result)
    } catch (error) {
      setRestorePreview(null)
      setRestoreMessage(String(error.message || error))
    } finally {
      setRestoreBusy(false)
    }
  }

  const runRestore = async () => {
    setRestoreBusy(true)
    setRestoreMessage('')
    try {
      const result = await rest('/backup/import', {
        method: 'POST',
        body: { bundle: restoreBundle, passphrase: restorePass }
      })
      setRestoreMessage(
        `Restored ${result.connections} connections, ${result.views} views, ${result.queries} queries.`
      )
      setRestorePreview(null)
      window.dispatchEvent(new CustomEvent('dbdesk:reload'))
    } catch (error) {
      setRestoreMessage(String(error.message || error))
    } finally {
      setRestoreBusy(false)
    }
  }

  const changeAppearance = (value) => {
    setAppearance(value)
    rest('/prefs', { method: 'POST', body: { appearance: value } }).catch(() => {})
    window.dispatchEvent(new CustomEvent('dbdesk:appearance', { detail: value }))
  }

  const toggleNotifications = (checked) => {
    setNotifyEnabled(checked)
    rest('/prefs', { method: 'POST', body: { notifications: checked } }).catch(() => {})
  }

  const changeFilterApply = (value) => {
    setFilterApply(value)
    try {
      uiSet('dbdesk.filterApply', value)
    } catch {
      /* private mode */
    }
  }

  const query = search.trim().toLowerCase()
  const visiblePages = SETTINGS_PAGES.filter(
    (entry) => !query || `${entry.label} ${entry.keywords}`.toLowerCase().includes(query)
  )
  const groups = [...new Set(visiblePages.map((entry) => entry.group))]
  const current = SETTINGS_PAGES.find((entry) => entry.id === page) || SETTINGS_PAGES[0]

  return (
    <>
    <div className="fixed inset-0 z-[60] flex items-stretch justify-center bg-black/40 p-0 backdrop-blur-[2px] sm:items-center sm:p-3">
      <div
        ref={panelRef}
        role="dialog"
        aria-modal="true"
        aria-label="Settings"
        className="flex h-[100dvh] w-full flex-col overflow-hidden border-0 bg-background sm:h-[min(90vh,840px)] sm:max-w-[1000px] sm:flex-row sm:rounded-[10px] sm:border sm:border-(--ui-stroke-secondary) sm:shadow-2xl">
        <aside className="flex w-full shrink-0 flex-col border-b border-(--ui-stroke-secondary) bg-(--ui-bg-secondary) sm:w-[232px] sm:border-r sm:border-b-0">
          <div className="px-2.5 pt-3">
            <button
              type="button"
              onClick={onClose}
              className="flex h-10 w-full cursor-pointer items-center gap-2 rounded-[6px] border-0 bg-transparent px-2 text-left text-[14px] text-(--ui-text-secondary) hover:bg-background hover:text-(--ui-text) sm:h-auto sm:py-1.5 sm:text-[12px]"
            >
              <Codicon name="arrow-left" className="text-[13px]" />
              Back to app
            </button>
          </div>
          <div className="px-2.5 pt-2 pb-1">
            <div className="relative">
              <Codicon
                name="search"
                className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-[12px] text-(--ui-text-tertiary)"
              />
              <input
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                placeholder="Search"
                aria-label="Search settings"
                className="h-11 w-full rounded-[6px] border border-(--ui-stroke-secondary) bg-background pr-2 pl-7 text-base outline-none placeholder:text-(--ui-text-tertiary) focus:border-primary/60 sm:h-8 sm:text-[12px]"
              />
            </div>
          </div>
          <nav className="flex shrink-0 flex-row gap-1 overflow-x-auto px-2.5 py-2 sm:min-h-0 sm:flex-1 sm:flex-col sm:gap-0 sm:overflow-y-auto sm:px-2.5">
            {groups.map((group) => (
              <div key={group} className="flex shrink-0 flex-row gap-1 sm:mb-3.5 sm:block sm:last:mb-0">
                <div className="hidden px-2 pb-1 text-[9.5px] font-semibold tracking-[0.08em] text-(--ui-text-tertiary) uppercase sm:block">
                  {group}
                </div>
                <div className="flex flex-row gap-1 sm:flex-col sm:gap-0.5">
                  {visiblePages
                    .filter((entry) => entry.group === group)
                    .map((entry) => (
                      <button
                        key={entry.id}
                        type="button"
                        onClick={() => setPage(entry.id)}
                        aria-current={page === entry.id ? 'page' : undefined}
                        className={cn(
                          'flex h-10 shrink-0 cursor-pointer items-center gap-2 rounded-[6px] border-0 px-3 text-left text-[13px] whitespace-nowrap transition-colors sm:h-auto sm:w-full sm:gap-2.5 sm:px-2 sm:py-1.5 sm:text-[12px]',
                          page === entry.id
                            ? 'bg-background font-medium text-(--ui-text) shadow-[inset_0_0_0_1px_var(--ui-stroke-secondary)]'
                            : 'bg-transparent text-(--ui-text-secondary) hover:bg-background hover:text-(--ui-text)'
                        )}
                      >
                        <Codicon name={entry.icon} className="w-3.5 text-[13px]" />
                        <span className="truncate">{entry.label}</span>
                      </button>
                    ))}
                </div>
              </div>
            ))}
            {visiblePages.length === 0 ? (
              <div className="px-2 py-4 text-[11px] leading-4 text-(--ui-text-tertiary)">
                No settings match “{search.trim()}”.
              </div>
            ) : null}
          </nav>
        </aside>

        <main className="flex min-w-0 flex-1 flex-col">
          <header className="flex shrink-0 items-start gap-2 px-4 pt-3 pb-3 sm:gap-3 sm:px-7 sm:pt-6 sm:pb-5">
            <div className="min-w-0 flex-1">
              <h2 className="text-[17px] font-semibold tracking-[-0.01em] sm:text-[19px]">Preferences</h2>
              <p className="mt-1 text-[12px] text-(--ui-text-tertiary)">{current.description}</p>
            </div>
            <button
              type="button"
              onClick={() => void openExternal(`${REPO_URL}/issues`)}
              className="mt-1 hidden cursor-pointer items-center gap-1 border-0 bg-transparent p-0 text-[11.5px] text-(--ui-text-tertiary) underline-offset-2 hover:text-(--ui-text) hover:underline sm:flex"
            >
              Help &amp; feedback
              <Codicon name="link-external" className="text-[11px]" />
            </button>
            <Button variant="ghost" size="sm" title="Close" onClick={onClose}>
              <Codicon name="close" />
            </Button>
          </header>

          <div className="min-h-0 flex-1 overflow-auto px-4 sm:px-7">
            <div className="flex max-w-[640px] flex-col gap-7 pb-8">
              {page === 'general' ? (
                <Section title="General">
                  <Row label="Version" hint="DB Desk for macOS">
                    <Badge variant="muted" size="xs">
                      {version}
                    </Badge>
                  </Row>
                  <Row label="Home page" hint="Downloads, screenshots and release notes.">
                    <Button
                      variant="secondary"
                      size="sm"
                      title={`Open ${HOMEPAGE_URL}`}
                      onClick={() => void openExternal(HOMEPAGE_URL)}
                    >
                      <Codicon name="link-external" /> dbdesk.app
                    </Button>
                  </Row>
                  <Row
                    label="Query timeout"
                    hint="Seconds a statement may run before it is stopped. 0 means no limit."
                  >
                    <div className="flex items-center gap-1.5">
                      <input
                        type="number"
                        min={0}
                        max={600}
                        step={5}
                        value={queryTimeout}
                        onChange={(event) => {
                          const raw = Number(event.target.value)
                          const seconds = Number.isFinite(raw)
                            ? Math.max(0, Math.min(600, Math.round(raw)))
                            : 30
                          setQueryTimeout(seconds)
                          rest('/prefs', { method: 'POST', body: { query_timeout: seconds } })
                            .then((value) => setQueryTimeout(value.query_timeout))
                            .catch(() => {})
                        }}
                        className="h-8 w-20 rounded-[3px] border border-(--ui-stroke-secondary) bg-background px-2 text-[12px] outline-none focus:border-primary/60"
                      />
                      <span className="text-[11px] text-(--ui-text-tertiary)">
                        {queryTimeout === 0 ? 'seconds · no limit' : 'seconds'}
                      </span>
                    </div>
                  </Row>
                  <Row
                    label="Applying a filter"
                    hint="Enter or Apply on one row makes only that filter active. Apply all still turns every row on."
                  >
                    <select
                      aria-label="Filter apply behaviour"
                      value={filterApply}
                      onChange={(event) => changeFilterApply(event.target.value)}
                      className="h-8 rounded-[5px] border border-(--ui-stroke-secondary) bg-background px-2 text-[11.5px] outline-none focus:border-primary/60"
                    >
                      <option value="one">Only that filter</option>
                      <option value="all">All filters</option>
                    </select>
                  </Row>
                </Section>
              ) : null}

              {page === 'appearance' ? (
                <Section title="Appearance">
                  <Row label="Theme" hint="System follows the macOS Light/Dark setting.">
                    <div className="flex overflow-hidden rounded-[4px] border border-(--ui-stroke-secondary)">
                      {[
                        ['system', 'System'],
                        ['light', 'Light'],
                        ['dark', 'Dark']
                      ].map(([value, label]) => (
                        <button
                          key={value}
                          type="button"
                          onClick={() => changeAppearance(value)}
                          className={cn(
                            'h-7 cursor-pointer border-0 px-3 text-[11px] font-medium',
                            appearance === value
                              ? 'bg-primary text-white'
                              : 'bg-background text-(--ui-text-secondary) hover:bg-(--ui-bg-secondary)'
                          )}
                        >
                          {label}
                        </button>
                      ))}
                    </div>
                  </Row>
                </Section>
              ) : null}

              {page === 'notifications' ? (
                <Section title="Notifications">
                  <Row
                    label="Native notifications"
                    hint={notifyState || 'Approval requests and production writes.'}
                  >
                    <label className="flex items-center gap-2 text-[11.5px]">
                      <input
                        type="checkbox"
                        checked={notifyEnabled}
                        onChange={(event) => toggleNotifications(event.target.checked)}
                      />
                      Enabled
                    </label>
                    <Button variant="secondary" size="sm" onClick={() => void testNotification()}>
                      Test
                    </Button>
                    {isMacOS() ? (
                      <Button
                        variant="ghost"
                        size="sm"
                        title="Post through Script Editor (works without a permission entry)"
                        onClick={() => void testNotification(true)}
                      >
                        Fallback
                      </Button>
                    ) : null}
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={diagBusy}
                      onClick={() => void runNotifyDiagnostics()}
                    >
                      {diagBusy ? 'Checking…' : 'Diagnostics'}
                    </Button>
                  </Row>
                  {notifyDiag ? (
                    <Block>
                      <div className="flex flex-col gap-1 rounded-[5px] border border-(--ui-stroke-secondary) bg-(--ui-bg-secondary) px-2 py-1.5 font-mono text-[10px] leading-4 text-(--ui-text-secondary)">
                        {notifyDiag.error ? (
                          <span>{notifyDiag.error}</span>
                        ) : (
                          <>
                            <span className="truncate" title={notifyDiag.path}>
                              bundle {notifyDiag.path || 'unknown'}
                            </span>
                            <span>
                              {notifyDiag.in_applications ? 'in /Applications' : 'not in /Applications'} ·{' '}
                              {notifyDiag.translocated ? 'translocated' : 'normal path'} ·{' '}
                              {notifyDiag.signature || 'unknown'} ·{' '}
                              {notifyDiag.signature_ok ? 'signature valid' : 'signature invalid'}
                            </span>
                            <span>
                              notification registration:{' '}
                              {notifyDiag.registered === 'found'
                                ? 'found'
                                : notifyDiag.registered === 'missing'
                                  ? 'not found'
                                  : 'unknown'}
                            </span>
                            {!notifyDiag.signature_ok && notifyDiag.signature_error ? (
                              <span className="whitespace-pre-wrap text-destructive">
                                {notifyDiag.signature_error}
                              </span>
                            ) : null}
                            {notifyDiag.translocated ? (
                              <span className="text-amber-600 dark:text-amber-300">
                                macOS is running a translocated copy. Move DB Desk to /Applications
                                and reopen it.
                              </span>
                            ) : null}
                          </>
                        )}
                      </div>
                      <Button
                        variant="secondary"
                        size="xs"
                        className="mt-2"
                        onClick={() => void openNotificationSettings()}
                      >
                        Open Notification Settings
                      </Button>
                    </Block>
                  ) : null}
                  <Block>
                    <div className="text-[10.5px] leading-4 text-(--ui-text-tertiary)">
                      Ad-hoc builds (no Apple Developer ID) lose their notification permission
                      on every update. If Test shows “Sent” but nothing appears, open
                      System Settings → Notifications → DB Desk, enable it and choose
                      <span className="font-medium"> Alerts</span>. The Fallback button posts
                      through Script Editor instead.
                    </div>
                  </Block>
                </Section>
              ) : null}

              {page === 'updates' ? (
                <Section title="Updates">
                  <Row
                    label="Check for updates"
                    hint={
                      updateState ||
                      'Downloads a signed build, verifies it and relaunches.'
                    }
                  >
                    {update ? (
                      <Button size="sm" onClick={() => void installUpdate()}>
                        Update to v{update.version}
                      </Button>
                    ) : (
                      <Button
                        variant="secondary"
                        size="sm"
                        disabled={checking}
                        onClick={() => void checkUpdates()}
                      >
                        {checking ? 'Checking…' : 'Check for updates'}
                      </Button>
                    )}
                  </Row>
                  <Row
                    label="Automatic updates"
                    hint="Checks in the background and installs quietly — the new version starts the next time DB Desk opens."
                  >
                    <label className="flex items-center gap-2 text-[11.5px] text-(--ui-text-secondary)">
                      <input
                        type="checkbox"
                        className="accent-primary"
                        checked={autoUpdate}
                        onChange={(event) => {
                          setAutoUpdateEnabled(event.target.checked)
                          setAutoUpdate(event.target.checked)
                          setUpdateState(
                            event.target.checked
                              ? 'Updates install automatically from now on'
                              : 'Automatic installs off — you will be asked first'
                          )
                        }}
                      />
                      {autoUpdate ? 'On' : 'Off'}
                    </label>
                  </Row>
                </Section>
              ) : null}

              {page === 'ai' ? (
                <Section title="AI provider">
                  <Block className="flex flex-col gap-2">
                    <Input
                      value={baseUrl}
                      placeholder="Base URL (https://api.openai.com/v1)"
                      onChange={(event) => setBaseUrl(event.target.value)}
                    />
                    {models.length > 0 && !customModel ? (
                      <div className="flex items-center gap-2">
                        <select
                          value={model}
                          onChange={(event) => setModel(event.target.value)}
                          className="h-8 min-w-0 flex-1 rounded-[5px] border border-(--ui-stroke-secondary) bg-background px-2 text-[11.5px] outline-none focus:border-primary/60"
                        >
                          {model && !models.includes(model) ? (
                            <option value={model}>{model}</option>
                          ) : null}
                          {models.map((name) => (
                            <option key={name} value={name}>
                              {name}
                            </option>
                          ))}
                        </select>
                        <Button variant="ghost" size="sm" onClick={() => setCustomModel(true)}>
                          Type
                        </Button>
                      </div>
                    ) : (
                      <div className="flex items-center gap-2">
                        <Input
                          value={model}
                          placeholder="Model (gpt-4o-mini)"
                          onChange={(event) => setModel(event.target.value)}
                        />
                        {models.length > 0 ? (
                          <Button variant="ghost" size="sm" onClick={() => setCustomModel(false)}>
                            Pick
                          </Button>
                        ) : null}
                      </div>
                    )}
                    <Input
                      type="password"
                      value={apiKey}
                      placeholder={config && config.configured ? 'API key saved' : 'API key'}
                      onChange={(event) => setApiKey(event.target.value)}
                    />
                  </Block>
                  <Block className="flex flex-wrap items-center gap-2">
                    <Button variant="secondary" size="sm" disabled={saving} onClick={() => void saveAi()}>
                      {saving ? 'Saving…' : 'Save'}
                    </Button>
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={detecting}
                      onClick={() => void detectModels()}
                    >
                      {detecting ? 'Detecting…' : 'Detect models'}
                    </Button>
                    <label className="flex items-center gap-1.5 text-[11px]">
                      <input
                        type="checkbox"
                        checked={aiComplete}
                        onChange={(event) => setAiComplete(event.target.checked)}
                      />
                      AI autocomplete ({chord('I')}, on by default)
                    </label>
                    {config && config.configured ? (
                      <Badge variant="outline" size="xs">
                        configured
                      </Badge>
                    ) : null}
                    <span className="text-[10.5px] text-(--ui-text-tertiary)">
                      Passwords never enter a prompt. Point at Ollama for local-only.
                    </span>
                    {aiMessage ? (
                      <span className="text-[10.5px] text-(--ui-text-secondary)">{aiMessage}</span>
                    ) : null}
                  </Block>
                </Section>
              ) : null}

              {page === 'mcp' ? (
                <Section title="MCP server">
                  <Row
                    label="Local agent access"
                    hint={
                      mcp && mcp.enabled
                        ? `Loopback only · ${mcp.tools} tools · bearer token`
                        : 'Let Claude Desktop, Cursor or Hermes drive DB Desk over MCP.'
                    }
                  >
                    <label className="flex items-center gap-2 text-[11.5px]">
                      <input
                        type="checkbox"
                        checked={Boolean(mcp && mcp.enabled)}
                        disabled={mcpBusy || !mcp}
                        onChange={(event) => void updateMcp({ enabled: event.target.checked })}
                      />
                      Enabled
                    </label>
                    {mcp && mcp.enabled ? (
                      <Badge variant="outline" size="xs">
                        running
                      </Badge>
                    ) : null}
                  </Row>

                  {mcp && mcp.enabled ? (
                    <>
                      <Row label="Endpoint" hint="Streamable HTTP, JSON-RPC 2.0">
                        <code className="max-w-[260px] truncate rounded-[4px] border border-(--ui-stroke-secondary) bg-(--ui-bg-secondary) px-1.5 py-0.5 font-mono text-[10.5px]">
                          {mcp.endpoint}
                        </code>
                        <Button
                          variant="secondary"
                          size="sm"
                          onClick={() => void copyText(mcp.endpoint, 'Endpoint')}
                        >
                          Copy
                        </Button>
                      </Row>

                      <Row label="Token" hint="Stored 0600 · sent as Authorization: Bearer">
                        <code className="max-w-[180px] truncate rounded-[4px] border border-(--ui-stroke-secondary) bg-(--ui-bg-secondary) px-1.5 py-0.5 font-mono text-[10.5px]">
                          {mcpReveal ? mcp.token : mcp.token_hint || '…'}
                        </code>
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => setMcpReveal((value) => !value)}
                        >
                          {mcpReveal ? 'Hide' : 'Show'}
                        </Button>
                        <Button
                          variant="secondary"
                          size="sm"
                          onClick={() => void copyText(mcp.token, 'Token')}
                        >
                          Copy
                        </Button>
                        <Button
                          variant="ghost"
                          size="sm"
                          disabled={mcpBusy}
                          onClick={() => void rotateMcp()}
                        >
                          Rotate
                        </Button>
                      </Row>

                      <Row
                        label="Allow writes"
                        hint="Writable connections may run INSERT/UPDATE/DELETE. PROD writes are audited and notify, not approval-gated over MCP."
                      >
                        <label className="flex items-center gap-2 text-[11.5px]">
                          <input
                            type="checkbox"
                            checked={Boolean(mcp.allow_writes)}
                            disabled={mcpBusy}
                            onChange={(event) =>
                              void updateMcp({ allow_writes: event.target.checked })
                            }
                          />
                          Enabled
                        </label>
                      </Row>

                      <Block>
                        <div className="rounded-[4px] border border-amber-500/30 bg-amber-500/5 px-2.5 py-2 text-[10.5px] leading-4 text-(--ui-text-secondary)">
                          MCP clients can reach <strong>every saved connection</strong>, even
                          ones you have not opened in the picker. Tunnels open on demand.
                          Turn the server off (or quit DB Desk) to cut access.
                        </div>
                      </Block>

                      <Block className="flex flex-wrap items-center gap-2">
                        <Button
                          variant="secondary"
                          size="sm"
                          onClick={() =>
                            void copyText(JSON.stringify(mcp.stdio, null, 2), 'stdio config')
                          }
                        >
                          Copy stdio config
                        </Button>
                        <Button
                          variant="secondary"
                          size="sm"
                          onClick={() =>
                            void copyText(JSON.stringify(mcp.http, null, 2), 'HTTP config')
                          }
                        >
                          Copy HTTP config
                        </Button>
                        <span className="text-[10.5px] text-(--ui-text-tertiary)">
                          Paste into the agent&apos;s MCP servers list.
                        </span>
                      </Block>
                    </>
                  ) : null}

                  {mcpMessage ? (
                    <Block>
                      <span className="text-[10.5px] text-(--ui-text-secondary)">{mcpMessage}</span>
                    </Block>
                  ) : null}
                </Section>
              ) : null}

              {page === 'backup' ? (
                <Section title="Backup & restore">
                  <Row
                    label="Backup all"
                    hint="Connections, saved views and queries. Passwords are optional and encrypted."
                  >
                    <Button
                      variant="secondary"
                      size="sm"
                      onClick={() => {
                        setBackupMessage('')
                        setBackupOpen(true)
                      }}
                    >
                      Backup…
                    </Button>
                  </Row>
                  <Row
                    label="Restore"
                    hint="Merge a backup from another Mac. Passwords are asked again unless included."
                  >
                    <Button
                      variant="secondary"
                      size="sm"
                      onClick={() => {
                        setRestoreMessage('')
                        setRestorePreview(null)
                        setRestoreOpen(true)
                      }}
                    >
                      Restore…
                    </Button>
                  </Row>
                </Section>
              ) : null}

              {page === 'data' ? (
                <Section title="Data">
                  <Row label="Application data" hint="Encrypted connections, audit and tokens.">
                    <Button
                      variant="secondary"
                      size="sm"
                      onClick={() => void copyText(home, 'Data path')}
                    >
                      Copy
                    </Button>
                  </Row>
                  <Block>
                    <code className="block max-h-28 overflow-auto rounded-[4px] border border-(--ui-stroke-secondary) bg-(--ui-bg-secondary) p-2 font-mono text-[10.5px] leading-5 break-all whitespace-pre-wrap">
                      {home || '…'}
                    </code>
                  </Block>
                </Section>
              ) : null}

              {page === 'about' ? (
                <Section title="About">
                  <Block>
                    <div className="flex flex-wrap items-center gap-2 text-[11px] text-(--ui-text-tertiary)">
                      <span>DB Desk {version}</span>
                      <span>·</span>
                      <button
                        type="button"
                        title={`Open ${HOMEPAGE_URL}`}
                        onClick={() => void openExternal(HOMEPAGE_URL)}
                        className="cursor-pointer border-0 bg-transparent p-0 font-[inherit] text-[inherit] underline-offset-2 hover:text-(--ui-text-secondary) hover:underline"
                      >
                        dbdesk.app
                      </button>
                      <span>·</span>
                      <span>MIT</span>
                      <span>·</span>
                      <button
                        type="button"
                        title={`Open ${REPO_URL}`}
                        onClick={() => void openExternal(REPO_URL)}
                        className="cursor-pointer border-0 bg-transparent p-0 font-mono text-[inherit] underline-offset-2 hover:text-(--ui-text-secondary) hover:underline"
                      >
                        github.com/DBDesk/dbdesk-app
                      </button>
                    </div>
                  </Block>
                </Section>
              ) : null}
            </div>
          </div>
        </main>
      </div>
    </div>
      {backupOpen ? (
        <div className="fixed inset-0 z-[70] flex items-center justify-center bg-black/40 p-4">
          <div className="flex w-full max-w-[460px] flex-col gap-3 rounded-[8px] border border-(--ui-stroke-secondary) bg-background p-4 shadow-2xl">
            <div className="flex items-center gap-2">
              <Codicon name="cloud-upload" className="text-primary" />
              <span className="text-[13px] font-semibold">Backup all</span>
              <span className="flex-1" />
              <Button variant="ghost" size="sm" title="Close" onClick={() => setBackupOpen(false)}>
                <Codicon name="close" />
              </Button>
            </div>
            <label className="flex items-center gap-2 text-[11.5px]">
              <input
                type="checkbox"
                checked={backupSecrets}
                onChange={(event) => setBackupSecrets(event.target.checked)}
              />
              Include database passwords (encrypted)
            </label>
            {backupSecrets ? (
              <Input
                type="password"
                value={backupPass}
                placeholder="Passphrase (min 8 characters)"
                onChange={(event) => setBackupPass(event.target.value)}
              />
            ) : (
              <div className="text-[10.5px] leading-4 text-(--ui-text-tertiary)">
                Without passwords, restore opens each connection without a password and
                asks you to fill it in.
              </div>
            )}
            {backupMessage ? (
              <div className="text-[10.5px] text-(--ui-text-secondary)">{backupMessage}</div>
            ) : null}
            <div className="flex items-center gap-2">
              <Button size="sm" disabled={backupBusy} onClick={() => void exportBackup()}>
                {backupBusy ? 'Preparing…' : 'Download backup'}
              </Button>
              <Button variant="ghost" size="sm" onClick={() => setBackupOpen(false)}>
                Cancel
              </Button>
            </div>
          </div>
        </div>
      ) : null}

      {restoreOpen ? (
        <div className="fixed inset-0 z-[70] flex items-center justify-center bg-black/40 p-4">
          <div className="flex max-h-[90vh] w-full max-w-[500px] flex-col gap-3 overflow-auto rounded-[8px] border border-(--ui-stroke-secondary) bg-background p-4 shadow-2xl">
            <div className="flex items-center gap-2">
              <Codicon name="cloud-download" className="text-primary" />
              <span className="text-[13px] font-semibold">Restore backup</span>
              <span className="flex-1" />
              <Button variant="ghost" size="sm" title="Close" onClick={() => setRestoreOpen(false)}>
                <Codicon name="close" />
              </Button>
            </div>
            <input
              type="file"
              accept=".dbdesk,.json,application/json"
              onChange={(event) => void pickRestoreFile(event)}
              className="text-[11px]"
            />
            {restoreName ? (
              <div className="truncate font-mono text-[10.5px] text-(--ui-text-tertiary)">
                {restoreName}
              </div>
            ) : null}
            <Input
              type="password"
              value={restorePass}
              placeholder="Passphrase (if the backup is encrypted)"
              onChange={(event) => setRestorePass(event.target.value)}
            />
            {restorePreview ? (
              <div className="flex flex-col gap-1 rounded-[5px] border border-(--ui-stroke-secondary) bg-(--ui-bg-secondary) px-2.5 py-2 text-[10.5px] text-(--ui-text-secondary)">
                <span>
                  {restorePreview.count} connections · {restorePreview.views} views ·{' '}
                  {restorePreview.queries} queries
                </span>
                {restorePreview.connections.slice(0, 8).map((item) => (
                  <span key={`${item.name}-${item.database}`} className="truncate font-mono">
                    {item.kind} · {item.name} · {item.database}
                    {item.has_password ? ' · password included' : ''}
                  </span>
                ))}
              </div>
            ) : null}
            {restoreMessage ? (
              <div className="text-[10.5px] text-(--ui-text-secondary)">{restoreMessage}</div>
            ) : null}
            <div className="flex flex-wrap items-center gap-2">
              <Button
                variant="secondary"
                size="sm"
                disabled={restoreBusy || !restoreBundle}
                onClick={() => void previewRestore()}
              >
                {restoreBusy ? 'Reading…' : 'Preview'}
              </Button>
              <Button
                size="sm"
                disabled={restoreBusy || !restoreBundle}
                onClick={() => void runRestore()}
              >
                Restore
              </Button>
              <Button variant="ghost" size="sm" onClick={() => setRestoreOpen(false)}>
                Cancel
              </Button>
            </div>
          </div>
        </div>
      ) : null}
    </>
  )
}
