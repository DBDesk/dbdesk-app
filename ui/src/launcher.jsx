import React, { useEffect, useMemo, useRef, useState } from 'react'

import { Badge, Button, Codicon, cn, host, rest } from './sdk-shim.jsx'
import { connectFailures, onConnectFailures } from './connect-failures.js'
import { chord } from './platform.js'
import { connectionTarget } from './connection-target.js'
import { checkOnce, downloadOnce, relaunchApp, subscribeUpdate } from './updates.js'
import { ExportDialog, ImportDialog } from './bundle-dialogs.jsx'
import SetupDialog from './setup-dialog.jsx'
import { dbdConfirm } from './plugin.js'

const KINDS = {
  postgres: { label: 'PostgreSQL', icon: 'database', tone: 'text-sky-600 dark:text-sky-400' },
  mysql: { label: 'MySQL', icon: 'database', tone: 'text-amber-600 dark:text-amber-400' },
  mariadb: { label: 'MariaDB', icon: 'database', tone: 'text-teal-600 dark:text-teal-400' },
  sqlserver: { label: 'SQL Server', icon: 'database', tone: 'text-red-600 dark:text-red-400' },
  redshift: { label: 'Amazon Redshift', icon: 'cloud', tone: 'text-indigo-600 dark:text-indigo-400' },
  cockroachdb: { label: 'CockroachDB', icon: 'database', tone: 'text-lime-600 dark:text-lime-400' },
  greenplum: { label: 'Greenplum', icon: 'database', tone: 'text-emerald-700 dark:text-emerald-300' },
  singlestore: { label: 'SingleStore', icon: 'database', tone: 'text-fuchsia-600 dark:text-fuchsia-400' },
  clickhouse: { label: 'ClickHouse', icon: 'graph', tone: 'text-yellow-600 dark:text-yellow-400' },
  mongodb: { label: 'MongoDB', icon: 'database', tone: 'text-green-600 dark:text-green-400' },
  redis: { label: 'Redis / Valkey', icon: 'database', tone: 'text-red-600 dark:text-red-400' },
  sqlite: { label: 'SQLite', icon: 'file', tone: 'text-emerald-600 dark:text-emerald-400' },
  duckdb: { label: 'DuckDB', icon: 'graph', tone: 'text-yellow-700 dark:text-yellow-300' },
  elasticsearch: { label: 'Elasticsearch', icon: 'search', tone: 'text-cyan-600 dark:text-cyan-400' },
  influxdb3: { label: 'InfluxDB 3', icon: 'graph', tone: 'text-purple-600 dark:text-purple-400' },
  libsql: { label: 'libSQL', icon: 'cloud', tone: 'text-teal-600 dark:text-teal-400' },
  d1: { label: 'Cloudflare D1', icon: 'cloud', tone: 'text-orange-600 dark:text-orange-400' },
  mcp: { label: 'MCP', icon: 'plug', tone: 'text-purple-600 dark:text-purple-400' },
  http: { label: 'HTTP gateway', icon: 'cloud', tone: 'text-blue-600 dark:text-blue-400' }
}

function kindOf(connection) {
  const key =
    connection.flavor === 'mariadb'
      ? 'mariadb'
      : connection.kind || 'postgres'
  // Falling back to PostgreSQL mislabelled every new engine until its label was added
  // here; show the raw kind instead, so a gap looks like a gap.
  return KINDS[key] || { label: key, icon: 'database', tone: 'text-(--ui-text-tertiary)' }
}

// The address line comes from one rule (ui/src/connection-target.js): a file is a path, a URL engine is its URL,
// and only a server is host:port/database. Printing host:port/db for every engine produced `:///tmp/a.duckdb`.
const targetOf = connectionTarget

function ConnectionRow({ connection, onOpen, onExport, onMenu }) {
  const kind = kindOf(connection)
  // Read straight from the record rather than through a prop: the list re-renders when it changes, and a card that
  // has to be handed its own failure from three levels up is a card nobody keeps in step.
  const failed = connectFailures()[connection.id]
  return (
    <div
      className={cn(
        'group flex items-center gap-1 rounded-[6px] border border-transparent',
        'hover:border-(--ui-stroke-secondary) hover:bg-(--ui-bg-secondary)'
      )}
    >
      <button
        type="button"
        onClick={() => onOpen(connection.id)}
        onContextMenu={(event) => {
          event.preventDefault()
          onMenu(connection, event.clientX, event.clientY)
        }}
        className="flex min-w-0 flex-1 items-center gap-3 rounded-[6px] px-3 py-2.5 text-left focus-visible:outline-none"
      >
        <span
          className={cn(
            'flex size-9 shrink-0 items-center justify-center rounded-[5px] border',
            'border-(--ui-stroke-secondary) bg-(--ui-bg-secondary)'
          )}
        >
          <Codicon name={kind.icon} className={cn('text-base', kind.tone)} />
        </span>
        <span className="flex min-w-0 flex-1 flex-col">
          {/* The name is how a person picks a connection; truncating it to "Settle…" hides the only thing that
              decides the click. It gets the full width and wraps, and the endpoint below takes the ellipsis.
              The badges sit on their own line so a long name never pushes them around. */}
          <span className="min-w-0 text-[13px] leading-snug font-medium break-words">{connection.name}</span>
          {connection.production || connection.readonly || failed ? (
            <span className="mt-0.5 flex flex-wrap items-center gap-1">
              {connection.production ? (
                <Badge variant="destructive" size="xs">
                  PROD
                </Badge>
              ) : null}
              {connection.readonly ? (
                <Badge variant="outline" size="xs">
                  read-only
                </Badge>
              ) : null}
              {/* The last attempt refused. The message rides on the title: a badge without the reason is a nag. */}
              {failed ? (
                <span title={failed.message || 'The last attempt failed'}>
                  <Badge variant="destructive" size="xs">
                    failed
                  </Badge>
                </span>
              ) : null}
            </span>
          ) : null}
          <span className="mt-0.5 flex min-w-0 items-center gap-1.5 text-[12px] text-(--ui-text-meta)">
            <span className="shrink-0">{kind.label}</span>
            <span className="shrink-0">·</span>
            {/* the host keeps the monospace, because digits line up; the size and colour above are what make it
                readable. The full target stays available on hover for the truncated case. */}
            <span className="truncate font-mono" title={targetOf(connection)}>
              {targetOf(connection)}
            </span>
          </span>
        </span>
        <Codicon
          name="chevron-right"
          className="shrink-0 text-(--ui-text-tertiary) opacity-0 transition-opacity group-hover:opacity-100"
        />
      </button>
      <button
        type="button"
        title="Export / share"
        onClick={() => onExport(connection)}
        className={cn(
          'mr-2 flex size-7 shrink-0 items-center justify-center rounded-[4px]',
          'text-(--ui-text-tertiary) opacity-0 transition-opacity',
          'hover:bg-(--ui-bg-quaternary) group-hover:opacity-100 focus-visible:opacity-100'
        )}
      >
        <Codicon name="link" />
      </button>
    </div>
  )
}

function ContextMenu({ menu, onClose, onOpen, onEdit, onClone, onTest, onExport, onDelete }) {
  const width = 210
  const left = Math.min(menu.x, window.innerWidth - width - 8)
  const top = Math.min(menu.y, window.innerHeight - 230)
  const item =
    'flex w-full items-center gap-2 px-2.5 py-1.5 text-left text-[12px] hover:bg-(--ui-bg-secondary)'
  return (
    <>
      <div
        className="fixed inset-0 z-40"
        onClick={onClose}
        onContextMenu={(event) => {
          event.preventDefault()
          onClose()
        }}
      />
      <div
        className="fixed z-50 flex flex-col rounded-[5px] border border-(--ui-stroke-secondary) bg-background py-1 shadow-xl"
        style={{ left, top, width }}
      >
        <button type="button" className={item} onClick={() => onOpen(menu.connection)}>
          <Codicon name="arrow-right" className="text-(--ui-text-tertiary)" />
          Open
        </button>
        <button type="button" className={item} onClick={() => onEdit(menu.connection)}>
          <Codicon name="edit" className="text-(--ui-text-tertiary)" />
          Edit connection
        </button>
        <button type="button" className={item} onClick={() => onClone(menu.connection)}>
          <Codicon name="copy" className="text-(--ui-text-tertiary)" />
          Clone connection
        </button>
        <button type="button" className={item} onClick={() => onTest(menu.connection)}>
          <Codicon name="debug-alt" className="text-(--ui-text-tertiary)" />
          Test connection
        </button>
        <button type="button" className={item} onClick={() => onExport(menu.connection)}>
          <Codicon name="link" className="text-(--ui-text-tertiary)" />
          Export / share…
        </button>
        <div className="my-1 h-px bg-(--ui-stroke-secondary)" />
        <button
          type="button"
          className={item + ' text-destructive'}
          onClick={() => onDelete(menu.connection)}
        >
          <Codicon name="trash" />
          Delete connection
        </button>
      </div>
    </>
  )
}

export default function Launcher({
  notice = '',
  onOpen,
  onNew,
  onEdit,
  onSetup,
  onSettings,
  onReviewDraft,
  resumeId = ''
}) {
  const [connections, setConnections] = useState([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [query, setQuery] = useState('')
  const [failures, setFailures] = useState(() => connectFailures())

  useEffect(() => onConnectFailures(setFailures), [])

  const [reloadKey, setReloadKey] = useState(0)
  const [importOpen, setImportOpen] = useState(false)
  const [setupOpen, setSetupOpen] = useState(false)
  const [exportTarget, setExportTarget] = useState(null)
  const [drafts, setDrafts] = useState([])
  const [menu, setMenu] = useState(null)
  const [update, setUpdate] = useState(null)
  const [updateState, setUpdateState] = useState('')
  const [checking, setChecking] = useState(false)
  const searchRef = useRef(null)

  useEffect(() => {
    let cancelled = false
    const loadDrafts = () => {
      rest('/connection-drafts')
        .then((result) => {
          if (!cancelled) setDrafts(result.drafts || [])
        })
        .catch(() => {})
    }
    loadDrafts()
    const timer = setInterval(loadDrafts, 5000)
    return () => {
      cancelled = true
      clearInterval(timer)
    }
  }, [reloadKey])

  useEffect(() => {
    const reload = () => setReloadKey((value) => value + 1)
    window.addEventListener('dbdesk:reload', reload)
    return () => window.removeEventListener('dbdesk:reload', reload)
  }, [])

  const dismissDraft = async (draftId) => {
    try {
      await rest(`/connection-drafts/${draftId}/dismissed`, { method: 'POST' })
      setDrafts((current) => current.filter((draft) => draft.id !== draftId))
    } catch {
      /* keep it visible */
    }
  }

  useEffect(() => {
    let cancelled = false
    setLoading(true)
    rest('/connections')
      .then((result) => {
        if (!cancelled) {
          setConnections(result.connections || [])
          setError('')
        }
      })
      .catch((reason) => {
        if (!cancelled) setError(reason.message || String(reason))
      })
      .finally(() => {
        if (!cancelled) setLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [reloadKey])

  useEffect(() => {
    searchRef.current?.focus()
  }, [])

  const checkForUpdates = async () => {
    if (!window.__TAURI_INTERNALS__ || checking) return
    setChecking(true)
    setUpdateState('')
    try {
      // shared with the pill and settings: one check, one handle, whichever surface asked first
      const found = await checkOnce()
      // whatever the previous check left behind is a Rust-side handle nobody will install
      setUpdate((previous) => {
        if (previous && previous !== found) void previous.close?.().catch(() => {})
        return found || null
      })
      if (!found) setUpdateState('Up to date')
    } catch (error) {
      setUpdateState(`Check failed: ${error.message || error}`)
    } finally {
      setChecking(false)
    }
  }

  useEffect(() => {
    void checkForUpdates()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const installUpdate = async () => {
    if (!update) return
    setUpdateState('Downloading…')
    let installed = false
    try {
      // Joins the download the pill may already be running instead of fetching the same release a second time,
      // which is how this bar and the corner pill came to show two different percentages.
      const unsubscribe = subscribeUpdate((state) => {
        if (state.percent != null) setUpdateState(`${state.percent}%`)
        if (state.phase === 'ready') setUpdateState('Installing…')
      })
      try {
        await downloadOnce(update)
      } finally {
        unsubscribe()
      }
      installed = true
      setUpdateState('Restarting…')
      // the module was loaded at launch, so this resolves from memory even though the bundle on disk just changed
      await relaunchApp()
    } catch (error) {
      // once the bundle has been replaced, the update *is* installed — a failed restart is not a failed update,
      // and saying so sends the person to the one thing that works
      setUpdateState(
        installed
          ? 'Installed — quit and open DB Desk again to finish.'
          : `Update failed: ${error.message || error}`,
      )
    }
  }

  useEffect(() => {
    if (!menu) return
    const onKey = (event) => {
      if (event.key === 'Escape') setMenu(null)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [menu])

  const testConnection = async (connection) => {
    setMenu(null)
    try {
      const result = await rest('/connections/test', {
        method: 'POST',
        body: { id: connection.id }
      })
      host.notify({
        kind: 'success',
        message: `Connected: ${result.server.version || connection.name}`
      })
    } catch (error) {
      host.notify({ kind: 'error', message: String(error.message || error) })
    }
  }

  const cloneConnection = async (connection) => {
    setMenu(null)
    setError('')
    try {
      const result = await rest(`/connections/${connection.id}/clone`, {
        method: 'POST'
      })
      setReloadKey((value) => value + 1)
      host.notify({ kind: 'info', message: `Cloned “${connection.name}”` })
      return result
    } catch (reason) {
      setError(String(reason.message || reason))
    }
  }

  const deleteConnection = async (connection) => {
    setMenu(null)
    if (!(await dbdConfirm(`Delete connection "${connection.name}"?`, 'Delete'))) return
    try {
      await rest(`/connections/${connection.id}`, { method: 'DELETE' })
      setReloadKey((value) => value + 1)
      host.notify({ kind: 'success', message: `Deleted “${connection.name}”` })
    } catch (error) {
      host.notify({ kind: 'error', message: String(error.message || error) })
    }
  }

  const groups = useMemo(() => {
    const needle = query.trim().toLowerCase()
    const matching = connections.filter((connection) => {
      if (!needle) return true
      const kind = kindOf(connection)
      return [connection.name, connection.group, connection.dbname, connection.host, targetOf(connection), kind.label]
        .filter(Boolean)
        .some((value) => String(value).toLowerCase().includes(needle))
    })
    const byGroup = new Map()
    for (const connection of matching) {
      const name = (connection.group || '').trim() || 'Ungrouped'
      if (!byGroup.has(name)) byGroup.set(name, [])
      byGroup.get(name).push(connection)
    }
    return [...byGroup.entries()].sort((a, b) => {
      if (a[0] === 'Ungrouped') return 1
      if (b[0] === 'Ungrouped') return -1
      return a[0].localeCompare(b[0])
    })
  }, [connections, query])

  const flat = groups.flatMap(([, items]) => items)
  const resume = connections.find((connection) => connection.id === resumeId) || null
  const resumeKind = resume ? kindOf(resume) : null

  return (
    <div className="flex h-full min-h-0 flex-col overflow-auto bg-background text-foreground">
      <div className="mx-auto flex w-full max-w-[2100px] flex-col gap-4 px-4 py-5 sm:gap-5 sm:px-6 sm:py-10 lg:px-10 xl:px-14 2xl:py-14">
        <div className="flex flex-wrap items-center gap-2 sm:gap-3">
          <span className="flex size-11 items-center justify-center rounded-[10px] bg-primary/10 text-primary">
            <Codicon name="database" className="text-xl" />
          </span>
          <div className="min-w-0">
            <h1 className="whitespace-nowrap text-lg font-semibold tracking-tight">DB Desk</h1>
            <p className="text-[12px] text-(--ui-text-tertiary) sm:text-[11.5px]">
              Choose a connection to open
            </p>
          </div>
          <span className="flex-1" />
          <button
            type="button"
            onClick={onSettings}
            title={`Settings (${chord(',')})`}
            className={cn(
              'flex size-10 items-center justify-center rounded-[4px] border border-(--ui-stroke-secondary) sm:size-8',
              'bg-transparent text-(--ui-text-secondary) hover:bg-(--ui-bg-secondary)'
            )}
          >
            <Codicon name="settings-gear" />
          </button>
          <button
            type="button"
            onClick={() => setSetupOpen(true)}
            className={cn(
              'flex h-10 items-center gap-1.5 rounded-[4px] border border-(--ui-stroke-secondary) sm:h-8',
              'bg-transparent px-3 text-sm font-medium hover:bg-(--ui-bg-secondary) sm:text-xs'
            )}
          >
            <Codicon name="sparkle" className="text-primary" />
            AI setup
          </button>
          <button
            type="button"
            onClick={() => setImportOpen(true)}
            className={cn(
              'flex h-10 items-center gap-1.5 rounded-[4px] border border-(--ui-stroke-secondary) sm:h-8',
              'bg-transparent px-3 text-sm font-medium hover:bg-(--ui-bg-secondary) sm:text-xs'
            )}
          >
            <Codicon name="cloud-download" />
            Import
          </button>
          {connections.length ? (
            <button
              type="button"
              onClick={onNew}
              className={cn(
                'flex h-10 items-center gap-1.5 rounded-[4px] border border-(--ui-stroke-secondary) sm:h-8',
                'bg-(--ui-bg-secondary) px-3 text-sm font-medium hover:bg-(--ui-bg-quaternary) sm:text-xs'
              )}
            >
              <Codicon name="add" />
              New connection
            </button>
          ) : null}
        </div>

        {resume ? (
          <button
            type="button"
            onClick={() => onOpen(resume.id)}
            title="Return to the last database you had open"
            className={cn(
              'flex items-center gap-3 rounded-[6px] border border-primary/30 bg-primary/5 px-3 py-2.5 text-left',
              'hover:bg-primary/10 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-primary/50'
            )}
          >
            <span className="flex size-9 shrink-0 items-center justify-center rounded-[5px] border border-primary/20 bg-background">
              <Codicon name={resumeKind.icon} className={cn('text-base', resumeKind.tone)} />
            </span>
            <span className="flex min-w-0 flex-1 flex-col">
              <span className="text-[10px] font-medium tracking-wide text-(--ui-text-meta) uppercase">
                Continue where you left off
              </span>
              <span className="flex min-w-0 flex-wrap items-center gap-1.5">
                <span className="truncate text-[13px] font-medium">{resume.name}</span>
                <span className="shrink-0 text-[10.5px] text-(--ui-text-meta)">
                  {resumeKind.label}
                </span>
                {resume.production ? (
                  <Badge variant="destructive" size="xs">
                    PROD
                  </Badge>
                ) : null}
                {resume.readonly ? (
                  <Badge variant="outline" size="xs">
                    read-only
                  </Badge>
                ) : null}
              </span>
            </span>
            <span className="flex shrink-0 items-center gap-1 text-[12px] font-medium text-primary">
              Resume
              <Codicon name="arrow-right" />
            </span>
          </button>
        ) : null}

        {drafts.length ? (
          <div className="flex flex-col gap-2">
            {drafts.map((draft) => (
              <div
                key={draft.id}
                className="flex items-center gap-3 rounded-[6px] border border-primary/30 bg-primary/5 px-3 py-2"
              >
                <Codicon name="sparkle" className="shrink-0 text-primary" />
                <div className="min-w-0 flex-1">
                  <div className="truncate text-[12px] font-medium">
                    Agent drafted “{draft.draft.name}”
                  </div>
                  <div className="truncate text-[10.5px] text-(--ui-text-meta)">
                    {draft.draft.kind} · {draft.draft.dbname}
                    {draft.draft.host ? ` · ${draft.draft.host}` : ''} · password needed
                  </div>
                  {draft.note ? (
                    <div className="truncate text-[10px] text-(--ui-text-meta)">
                      {draft.note}
                    </div>
                  ) : null}
                </div>
                <button
                  type="button"
                  onClick={() => onReviewDraft(draft)}
                  className="flex h-7 shrink-0 items-center gap-1 rounded-[4px] bg-primary px-2.5 text-xs font-medium text-white hover:opacity-90"
                >
                  Review
                </button>
                <button
                  type="button"
                  onClick={() => void dismissDraft(draft.id)}
                  className="flex h-7 shrink-0 items-center rounded-[4px] border border-(--ui-stroke-secondary) px-2.5 text-xs hover:bg-(--ui-bg-secondary)"
                >
                  Dismiss
                </button>
              </div>
            ))}
          </div>
        ) : null}

        <div className="relative w-full max-w-[560px]">
          <Codicon
            name="search"
            className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 text-(--ui-text-tertiary)"
          />
          <input
            ref={searchRef}
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter' && flat[0]) onOpen(flat[0].id)
              if (event.key === 'Escape') setQuery('')
            }}
            placeholder="Search connections…"
            className={cn(
              'h-11 w-full rounded-[5px] border border-(--ui-stroke-secondary) bg-background pl-8 pr-3 sm:h-9',
              'text-base outline-none placeholder:text-(--ui-text-tertiary) focus:border-primary/60 sm:text-xs'
            )}
          />
          <span className="pointer-events-none absolute top-1/2 right-3 hidden -translate-y-1/2 text-[10px] text-(--ui-text-meta) sm:block">
            ⏎ open
          </span>
        </div>

        {notice ? (
          <div
            role="alert"
            className="rounded-[4px] border border-destructive/30 bg-destructive/10 px-3 py-2 text-[11px] text-destructive"
          >
            Could not connect — {notice}
          </div>
        ) : null}

        {error ? (
          <div className="rounded-[4px] bg-destructive/10 px-3 py-2 font-mono text-[11px] text-destructive">
            {error}
          </div>
        ) : null}

        {loading ? (
          <div className="px-1 py-8 text-xs text-(--ui-text-tertiary)">Loading connections…</div>
        ) : !connections.length ? (
          <div className="flex flex-col items-center gap-3 rounded-[6px] border border-dashed border-(--ui-stroke-secondary) px-4 py-8 text-center sm:px-6 sm:py-14">
            <Codicon name="database" className="text-2xl text-(--ui-text-tertiary)" />
            <div className="text-[13px] font-medium">No connections yet</div>
            <div className="text-[13px] leading-5 text-(--ui-text-tertiary) sm:text-[11.5px] sm:leading-4">
              Add PostgreSQL, MySQL/MariaDB, SQL Server, ClickHouse, MongoDB, Redis/Valkey or a
              local SQLite file.
            </div>
            <button
              type="button"
              onClick={onNew}
              className="mt-1 flex h-8 items-center gap-1.5 rounded-[4px] bg-primary px-3 text-xs font-medium text-white hover:opacity-90"
            >
              <Codicon name="add" />
              New connection
            </button>
          </div>
        ) : !flat.length ? (
          <div className="px-1 py-8 text-xs text-(--ui-text-tertiary)">
            Nothing matches “{query}”.
          </div>
        ) : (
          <div className="dbd-conn-grid">
            {/* The list used to be one column whatever the window size, which left most of a wide
                screen empty. Groups become columns of cards — and when there is only one group its
                connections spread across the columns themselves, so a wide window is not a wide
                empty margin. */}
            {groups.map(([group, items]) =>
              groups.length === 1 ? (
                [<div
                  key={`h:${group}`}
                  className="dbd-conn-grid-heading px-3 pb-1 text-[10px] font-semibold tracking-wide text-(--ui-text-meta) uppercase"
                >
                  {group === 'Ungrouped' ? 'Connections' : group}
                </div>].concat(
                  items.map((connection) => (
                    <ConnectionRow
                      key={connection.id}
                      connection={connection}
                      onOpen={onOpen}
                      onExport={setExportTarget}
                      onMenu={(connection, x, y) => setMenu({ connection, x, y })}
                    />
                  ))
                )
              ) : (
                <div key={group} className="dbd-conn-group">
                  <div className="px-3 pb-1 text-[10px] font-semibold tracking-wide text-(--ui-text-meta) uppercase">
                    {group === 'Ungrouped' ? 'Connections' : group}
                  </div>
                  {items.map((connection) => (
                    <ConnectionRow
                      key={connection.id}
                      connection={connection}
                      onOpen={onOpen}
                      onExport={setExportTarget}
                      onMenu={(connection, x, y) => setMenu({ connection, x, y })}
                    />
                  ))}
                </div>
              )
            )}
          </div>
        )}

        {window.__TAURI_INTERNALS__ && update ? (
          <div className="flex flex-wrap items-center gap-2 rounded-[5px] border border-(--ui-stroke-secondary) bg-(--ui-bg-secondary) px-3 py-2">
            <Codicon name="cloud-download" className="text-primary" />
            <span className="text-[12px] font-medium">
              Update available — v{update.version}
            </span>
            <span className="text-[10.5px] text-(--ui-text-meta)">
              {updateState || 'Download and restart to apply.'}
            </span>
            <span className="flex-1" />
            <Button size="sm" onClick={() => void installUpdate()} disabled={updateState === 'Installing…'}>
              Update now
            </Button>
          </div>
        ) : null}

        <div className="flex flex-wrap items-center gap-2 pt-1 text-[11.5px] text-(--ui-text-meta) sm:text-[10.5px]">
          <span>Credentials are encrypted on this device. Connections never leave it.</span>

        </div>
      </div>

      {importOpen ? (
        <ImportDialog
          onClose={() => setImportOpen(false)}
          onImported={() => {
            setImportOpen(false)
            setReloadKey((value) => value + 1)
          }}
        />
      ) : null}
      {exportTarget ? (
        <ExportDialog connection={exportTarget} onClose={() => setExportTarget(null)} />
      ) : null}
      {setupOpen ? (
        <SetupDialog
          onClose={() => setSetupOpen(false)}
          onUse={(draft) => {
            setSetupOpen(false)
            onSetup(draft)
          }}
        />
      ) : null}
      {menu ? (
        <ContextMenu
          menu={menu}
          onClose={() => setMenu(null)}
          onOpen={(connection) => {
            setMenu(null)
            onOpen(connection.id)
          }}
          onEdit={(connection) => {
            setMenu(null)
            onEdit(connection.id)
          }}
          onClone={cloneConnection}
          onTest={testConnection}
          onExport={(connection) => {
            setMenu(null)
            setExportTarget(connection)
          }}
          onDelete={deleteConnection}
        />
      ) : null}
    </div>
  )
}
