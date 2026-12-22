/* The standalone build has no Hermes runtime, so MCP connections cannot run. */
globalThis.__DBDESK_STANDALONE__ = true

import './app.css'
import '@vscode/codicons/dist/codicon.css'

import React, { useEffect, useState } from 'react'
import { createRoot } from 'react-dom/client'

import plugin, { ConnectionSheet, DbDesk } from './plugin.js'
import Launcher from './launcher.jsx'
import SettingsDialog from './settings-dialog.jsx'
import { isMacOS, sendNativeNotification } from './notify.js'
import { HOMEPAGE_URL, openExternal } from './open-link.js'
import { registerServiceWorker } from './pwa.js'
import UpdatePill from './update-pill.jsx'
import { preloadUpdateModules } from './updates.js'
import { rest, onNotify } from './sdk-shim.jsx'
import { installEasterEgg } from './easter-egg.js'
import { hydrateUiState, uiGet, uiSet } from './ui-state.js'

const ACTIVE_KEY = 'dbdesk.activeConnection'
// Injected by vite.config.js from package.json — never hand-written here again.
const APP_VERSION = typeof __APP_VERSION__ === 'string' ? __APP_VERSION__ : '0.0.0'
const ZOOM_KEY = 'dbdesk.zoom'
const ZOOM_STEPS = [0.8, 0.9, 1, 1.1, 1.25, 1.5, 1.75, 2]

function readZoom() {
  const value = Number(uiGet(ZOOM_KEY))
  return ZOOM_STEPS.includes(value) ? value : 1
}

async function applyZoom(scale) {
  const value = ZOOM_STEPS.includes(scale) ? scale : 1
  uiSet(ZOOM_KEY, String(value))
  // The window frame must not zoom with the content: a title bar that doubles at 200% (and pushes the
  // macOS traffic lights into the middle of the window) reads as a bug. Undo the zoom on that one band.
  try {
    document.documentElement.style.setProperty('--dbdesk-titlebar-zoom', String(1 / value))
  } catch {
    /* no document (tests) */
  }
  if (window.__TAURI_INTERNALS__) {
    try {
      const { getCurrentWebviewWindow } = await import('@tauri-apps/api/webviewWindow')
      await getCurrentWebviewWindow().setZoom(value)
      return
    } catch {
      /* fall through to CSS zoom */
    }
  }
  document.documentElement.style.zoom = String(value)
}

function stepZoom(direction) {
  const current = readZoom()
  if (direction === 0) return 1
  const next =
    direction > 0
      ? ZOOM_STEPS.find((step) => step > current + 0.001) || ZOOM_STEPS[ZOOM_STEPS.length - 1]
      : [...ZOOM_STEPS].reverse().find((step) => step < current - 0.001) || ZOOM_STEPS[0]
  return next
}


const KIND_LABELS = {
  postgres: 'PostgreSQL',
  redshift: 'Amazon Redshift',
  cockroachdb: 'CockroachDB',
  greenplum: 'Greenplum',
  mysql: 'MySQL / MariaDB',
  mariadb: 'MariaDB',
  singlestore: 'SingleStore',
  sqlserver: 'SQL Server',
  clickhouse: 'ClickHouse',
  sqlite: 'SQLite',
  duckdb: 'DuckDB',
  elasticsearch: 'Elasticsearch',
  influxdb3: 'InfluxDB 3',
  libsql: 'libSQL',
  d1: 'Cloudflare D1',
  mcp: 'MCP',
  http: 'HTTP gateway'
}

function StatusBar({ connection, failed }) {
  return (
    <div className="flex h-8 shrink-0 items-center gap-3 border-t border-(--ui-stroke-secondary) bg-(--ui-bg-sidebar) px-3 text-[12px] text-(--ui-text-tertiary) sm:h-7 sm:text-[10.5px]">
      <span className="flex items-center gap-1.5">
        <span
          className={
            'size-1.5 rounded-full ' +
            (failed ? 'bg-red-500' : connection ? 'bg-emerald-500' : 'bg-(--ui-text-tertiary) opacity-50')
          }
        />
        <span className="text-(--ui-text-secondary)">
          {failed ? 'Connection failed' : connection ? 'Connected' : 'No connection'}
        </span>
      </span>
      {/* Name, engine and the write mode are the first things to go when the bar has
          390px to work with — "Connected" plus the version is what has to survive. */}
      {connection ? <span className="hidden truncate sm:inline">{connection.name}</span> : null}
      {connection ? (
        <span className="hidden truncate sm:inline">
          {KIND_LABELS[connection.flavor === 'mariadb' ? 'mariadb' : connection.kind] ||
            connection.kind}
        </span>
      ) : null}
      {connection ? (
        <span className="hidden whitespace-nowrap sm:inline">
          {connection.readonly ? 'read-only' : 'writes allowed'}
        </span>
      ) : null}
      <span className="flex-1" />
      <span>
        DB Desk {APP_VERSION}{' '}
        <button
          type="button"
          title={`Open ${HOMEPAGE_URL.replace('https://', '')}`}
          onClick={() => void openExternal(HOMEPAGE_URL)}
          className="cursor-pointer border-0 bg-transparent p-0 font-[inherit] text-[inherit] text-(--ui-text-tertiary) underline-offset-2 hover:text-(--ui-text-secondary) hover:underline"
        >
          dbdesk.app
        </button>
      </span>
    </div>
  )
}

/* Follow the OS light/dark preference (the page uses the `dark:` variant). */
const scheme = window.matchMedia('(prefers-color-scheme: dark)')
let appearance = 'system'
const applyScheme = () => {
  const dark = appearance === 'dark' || (appearance === 'system' && scheme.matches)
  document.documentElement.classList.toggle('dark', dark)
}
applyScheme()
scheme.addEventListener('change', () => {
  if (appearance === 'system') applyScheme()
})
window.addEventListener('dbdesk:appearance', (event) => {
  const value = event.detail
  appearance = ['system', 'light', 'dark'].includes(value) ? value : 'system'
  applyScheme()
})
rest('/prefs')
  .then((prefs) => {
    appearance = prefs.appearance || 'system'
    applyScheme()
  })
  .catch(() => {})

/* Register the page exactly like the Hermes plugin host does: this injects the
 * page's stylesheet and hands it the REST helper. */
plugin.register({
  rest,
  onDispose() {},
  registerMany() {}
})

let nextToast = 1

function Toasts() {
  const [items, setItems] = useState([])

  useEffect(
    () =>
      onNotify((payload) => {
        const id = nextToast++
        const kind = payload.kind || 'info'
        setItems((current) => [...current.slice(-2), { id, kind, message: payload.message || '' }])
        setTimeout(() => {
          setItems((current) => current.filter((item) => item.id !== id))
        }, 4000)
      }),
    []
  )

  if (!items.length) return null
  return (
    <div className="dbd-toasts">
      {items.map((item) => (
        <div key={item.id} className="dbd-toast" data-kind={item.kind} role="status">
          {item.message}
        </div>
      ))}
    </div>
  )
}


function useNativeNotifications() {
  useEffect(() => {
    if (!window.__TAURI_INTERNALS__) return
    let cancelled = false
    let timer = null
    let seenApprovals = null
    let lastAudit = null

    const tick = async () => {
      if (cancelled || !seenApprovals) return
      try {
        const prefs = await rest('/prefs')
        if (!prefs.notifications) return
      } catch {
        /* server starting */
      }
      try {
        const approvals = await rest('/approvals?limit=50')
        for (const entry of approvals.approvals || []) {
          if (entry.status === 'pending' && !seenApprovals.has(entry.id)) {
            seenApprovals.add(entry.id)
            void sendNativeNotification(
              'DB Desk — approval required',
              `${entry.action} on ${entry.connection_name} (${entry.database})`
            )
          }
        }
        const audit = await rest('/audit?limit=50')
        for (const entry of (audit.entries || []).slice().reverse()) {
          const ts = Number(entry.ts) || 0
          if (ts <= lastAudit) continue
          lastAudit = Math.max(lastAudit, ts)
          if (!entry.production || entry.action === 'approval_requested') continue
          void sendNativeNotification(
            entry.ok ? 'DB Desk — production write' : 'DB Desk — production write failed',
            `${entry.action} on ${entry.connection_name} (${entry.database}) · ${entry.rows} row(s)`
          )
        }
      } catch {
        /* server starting or notifications unavailable */
      }
    }

    const setup = async () => {
      if (!isMacOS()) {
        try {
          const { isPermissionGranted, requestPermission } = await import(
            '@tauri-apps/plugin-notification'
          )
          let granted = await isPermissionGranted()
          if (!granted) granted = (await requestPermission()) === 'granted'
          if (!granted) return
        } catch {
          return
        }
      }
      try {
        const [approvals, audit] = await Promise.all([
          rest('/approvals?limit=50'),
          rest('/audit?limit=50')
        ])
        seenApprovals = new Set(
          (approvals.approvals || []).filter((entry) => entry.status === 'pending').map((entry) => entry.id)
        )
        lastAudit = Math.max(
          0,
          ...(audit.entries || []).map((entry) => Number(entry.ts) || 0)
        )
      } catch {
        seenApprovals = new Set()
        lastAudit = Date.now() / 1000
      }
      if (!cancelled) timer = setInterval(tick, 10000)
    }

    void setup()
    return () => {
      cancelled = true
      if (timer) clearInterval(timer)
    }
  }, [])
}

/**
 * The strip you grab to move the window.
 *
 * On macOS the window is configured with `titleBarStyle: Overlay`, so the system title bar is gone and the
 * traffic lights float over our content. Without a strip of our own, the only draggable pixels were a region
 * that looked exactly like the toolbar underneath — the user had to guess. So: a band that is one shade off
 * the toolbar, a hairline under it, and `data-tauri-drag-region` across the whole thing, which is what makes
 * Tauri treat it as the window frame.
 *
 * Only in the packaged app (a browser tab must not show a fake title bar), and only on macOS — Windows and
 * Linux keep their native frame.
 */
function TitleBar() {
  const [shown, setShown] = useState(false)

  useEffect(() => {
    // 0.15.4 shipped this band with `titleBarStyle: Overlay` and the macOS app quit on launch — the window
    // config, not the React code, was the only change to window creation since 0.14.0, so it is off until the
    // crash is explained. With native decorations there is already a title bar; drawing a second one under it
    // would be a lie about where the window can be grabbed.
    const packaged = typeof window !== 'undefined' && Boolean(window.__TAURI_INTERNALS__)
    const ownsFrame = Boolean(window.__DBDESK_OWNS_FRAME__)
    setShown(packaged && ownsFrame && isMacOS())
  }, [])

  const zoom = () => {
    // double-clicking a macOS title bar zooms the window; that is what people expect to happen here
    import('@tauri-apps/api/window')
      .then((mod) => mod.getCurrentWindow().toggleMaximize())
      .catch(() => {})
  }

  if (!shown) return null
  return (
    <div
      className="dbd-titlebar"
      data-tauri-drag-region
      onDoubleClick={zoom}
      title="Drag to move the window · double-click to zoom"
      role="presentation"
    >
      <span className="dbd-titlebar-title" data-tauri-drag-region>
        DB Desk
      </span>
    </div>
  )
}

function Shell() {
  useNativeNotifications()
  useEffect(() => {
    if (!window.__TAURI_INTERNALS__) return undefined
    let unlisten
    let alive = true
    import('@tauri-apps/api/event')
      .then(({ listen }) =>
        listen('dbdesk-close-tab', () => {
          window.dispatchEvent(new CustomEvent('dbdesk-close-tab'))
        })
      )
      .then((stop) => {
        if (alive) unlisten = stop
        else stop()
      })
      .catch(() => {})
    return () => {
      alive = false
      if (unlisten) unlisten()
    }
  }, [])
  const [view, setView] = useState('connections')
  const [startNew, setStartNew] = useState(false)
  const [generation, setGeneration] = useState(0)
  const [active, setActive] = useState(null)
  const [editId, setEditId] = useState('')
  const [sheet, setSheet] = useState(null)
  const [connectError, setConnectError] = useState('')
  const [setupDraft, setSetupDraft] = useState(null)
  const [lastActiveId, setLastActiveId] = useState(() => {
    try {
      return localStorage.getItem(ACTIVE_KEY) || ''
    } catch {
      return ''
    }
  })
  const [settingsOpen, setSettingsOpen] = useState(false)

  useEffect(() => {
    if (view !== 'app') return
    if (editId || startNew) {
      // the workspace was entered to change a connection, not to use one: nothing is connected
      setActive(null)
      return
    }
    let cancelled = false
    let id = ''
    try {
      id = localStorage.getItem(ACTIVE_KEY) || ''
    } catch {
      /* private mode */
    }
    rest('/connections')
      .then((result) => {
        if (cancelled) return
        setActive((result.connections || []).find((item) => item.id === id) || null)
      })
      .catch(() => {})
    return () => {
      cancelled = true
    }
  }, [view, generation, editId, startNew])

  const closeAll = () => {
    // Closing every connection means the next visit is a fresh one: forget which connection was open last, or the
    // launcher greets you with "Continue where you left off" for something you just closed.
    try {
      localStorage.removeItem(ACTIVE_KEY)
    } catch {
      /* private mode */
    }
    setLastActiveId('')
    setActive(null)
    setView('connections')
  }

  // The red traffic light, on macOS, asks us to drop every connection rather than quit — the same thing the tab
  // menu's "Close all connections" does, so the launcher returns without offering to resume what was just closed.
  const closeAllRef = React.useRef(closeAll)
  closeAllRef.current = closeAll
  React.useEffect(() => {
    if (typeof window === 'undefined' || !window.__TAURI_INTERNALS__) return undefined
    let unlisten = null
    import('@tauri-apps/api/event')
      .then(({ listen }) => listen('dbdesk-close-all', () => closeAllRef.current()))
      .then((fn) => {
        unlisten = fn
      })
      .catch(() => {})
    return () => {
      if (unlisten) unlisten()
    }
  }, [])

  const open = (id) => {
    try {
      localStorage.setItem(ACTIVE_KEY, id)
    } catch {
      /* private mode */
    }
    setLastActiveId(id)
    setStartNew(false)
    setEditId('')
    setConnectError('')
    setGeneration((value) => value + 1)
    setView('app')
  }

  // Editing happens over the list, not instead of it: the page the person was reading stays where it was.
  const create = () => {
    setSheet({ startNew: true })
  }

  const edit = (id) => {
    setSheet({ id })
  }

  useEffect(() => {
    void applyZoom(readZoom())
  }, [])

  useEffect(() => {
    const handler = (event) => {
      if (!(event.metaKey || event.ctrlKey)) return
      if (event.key === ',') {
        event.preventDefault()
        setSettingsOpen((open) => !open)
        return
      }
      if (['+', '=', '-', '_', '0'].includes(event.key)) {
        event.preventDefault()
        const direction = event.key === '0' ? 0 : event.key === '+' || event.key === '=' ? 1 : -1
        void applyZoom(stepZoom(direction))
      }
    }
    window.addEventListener('keydown', handler)
    return () => window.removeEventListener('keydown', handler)
  }, [])

  // The horse. Installed once for the life of the window; it never intercepts a keystroke.
  useEffect(() => installEasterEgg(window), [])

  const setup = (draft) => {
    setSetupDraft(draft)
    setStartNew(true)
    setEditId('')
    setGeneration((value) => value + 1)
    setView('app')
  }

  if (view === 'connections') {
    return (
      <>
        <Launcher
          onOpen={open}
          onNew={create}
          onEdit={edit}
          onSetup={setup}
          onSettings={() => setSettingsOpen(true)}
          onReviewDraft={(entry) => setup({ ...entry.draft, _draftId: entry.id })}
          resumeId={lastActiveId}
          notice={connectError}
        />
        {sheet ? (
          <ConnectionSheet
            connectionId={sheet.id || ''}
            startNew={Boolean(sheet.startNew)}
            onClose={() => setSheet(null)}
            onSaved={() => {
              setSheet(null)
              window.dispatchEvent(new CustomEvent('dbdesk:reload'))
            }}
          />
        ) : null}
        <SettingsDialog
          open={settingsOpen}
          onClose={() => setSettingsOpen(false)}
          version={APP_VERSION}
        />
      </>
    )
  }
  return (
    <>
    <div className="flex h-full min-h-0 flex-col">
      <div className="min-h-0 flex-1">
        <DbDesk
          key={generation}
          startNew={startNew}
          editConnectionId={editId}
          initialDraft={setupDraft}
          onSettings={() => setSettingsOpen(true)}
          onHome={() => setView('connections')}
          onCloseAll={closeAll}
          onConnectFailed={(_id, message) => {
            setConnectError(message)
            setActive(null)
            setView('connections')
          }}
        />
      </div>
      <StatusBar connection={active} failed={!active && Boolean(connectError)} />
    </div>
    <SettingsDialog
      open={settingsOpen}
      onClose={() => setSettingsOpen(false)}
      version={APP_VERSION}
    />
    </>
  )
}

registerServiceWorker()

// The sidecar is the only store that survives a new port (every launch is a new origin), so wait for it
// before painting: a window that paints at 100% and then jumps to 150% is worse than one that pauses.
await hydrateUiState()
// The UI is served from inside the app bundle. Installing an update replaces that folder, so a module first
// requested *after* the install asks for a filename that no longer exists — load the restart path now, while it
// still does.
void preloadUpdateModules()
// plugin.js is copied verbatim into the Hermes plugin, so it cannot import this module; it asks the shell.
window.__dbdeskUi = { get: uiGet, set: uiSet }

createRoot(document.getElementById('root')).render(
  <>
    <div className="flex h-full min-h-0 flex-col">
      <TitleBar />
      <div className="min-h-0 flex-1">
        <Shell />
      </div>
    </div>
    <Toasts />
    <UpdatePill version={APP_VERSION} />
  </>
)
