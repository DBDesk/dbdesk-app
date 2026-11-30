/**
 * Where the window keeps what it should remember: zoom, last connection, open tabs, sidebar width.
 *
 * localStorage was the obvious choice and the wrong one here. The desktop app is served from a sidecar on
 * a *free* port (src-tauri picks one per launch), and storage is per origin — so every restart opened
 * `http://127.0.0.1:<a new port>` with an empty store. Zoom reset to 100%, the last connection was
 * forgotten, tabs vanished: not three bugs, one.
 *
 * So the source of truth is the sidecar's data folder (stable, same for the user and for hosted mode),
 * with localStorage kept as a synchronous cache so the first paint does not have to wait on the network.
 * Values stay strings, exactly like localStorage, so the call sites read the same.
 */

const ENDPOINT = '/ui-state'
const PENDING = new Map()
let cached = {}
let hydrating = null
let timer = 0

function rest(path, options) {
  return window.fetch(`/api${path}`, {
    headers: { 'Content-Type': 'application/json', ...(options && options.headers) },
    ...options
  }).then((response) => {
    if (!response.ok) throw new Error(`${response.status}`)
    return response.json()
  })
}

/** Pull the durable copy once per load, before the first render when the caller awaits it. */
export function hydrateUiState() {
  if (hydrating) return hydrating
  hydrating = rest(ENDPOINT)
    .then((data) => {
      cached = data && typeof data === 'object' ? data : {}
      for (const [key, value] of Object.entries(cached)) {
        try {
          if (typeof value === 'string') localStorage.setItem(key, value)
        } catch {
          /* private mode */
        }
      }
      return cached
    })
    .catch(() => {
      // Sidecar not up yet (or hosted mode without state): fall back to whatever the cache holds.
      cached = {}
      return cached
    })
  return hydrating
}

export function uiGet(key) {
  try {
    const local = localStorage.getItem(key)
    if (local !== null) return local
  } catch {
    /* private mode */
  }
  const value = cached[key]
  return typeof value === 'string' ? value : null
}

function flush() {
  timer = 0
  if (!PENDING.size) return
  const body = Object.fromEntries(PENDING)
  PENDING.clear()
  rest(ENDPOINT, { method: 'POST', body: JSON.stringify(body) }).catch(() => {
    // Keep the value in the cache; the next change sends both.
    for (const [key, value] of Object.entries(body)) {
      if (!(key in cached)) cached[key] = value
    }
  })
}

export function uiSet(key, value) {
  try {
    localStorage.setItem(key, value)
  } catch {
    /* private mode */
  }
  cached[key] = value
  PENDING.set(key, value)
  // Coalesce: dragging a sidebar fires this on every pointer move.
  if (!timer) timer = setTimeout(flush, 250)
}

export function uiSetNow(key, value) {
  uiSet(key, value)
  if (timer) {
    clearTimeout(timer)
    timer = 0
  }
  flush()
}
