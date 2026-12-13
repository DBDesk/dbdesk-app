/**
 * Which connections refused the last time someone tried them.
 *
 * The workspace hands a first-connect failure back to the list, and the list has to remember it long enough to say
 * something useful on the card — "this one failed, here is why" — instead of offering the same silent retry. Kept on
 * disk because the point of opening the app is usually to find out what happened last time.
 *
 * It is a record of the last attempt, not of the connection's health: a successful open clears it.
 */

const KEY = 'dbdesk.connectFailures'
const EVENT = 'dbdesk:connect-failures'

function read() {
  try {
    const raw = window.localStorage.getItem(KEY)
    const parsed = raw ? JSON.parse(raw) : {}
    return parsed && typeof parsed === 'object' ? parsed : {}
  } catch {
    // private mode, or something else wrote nonsense — an empty record is a safe answer
    return {}
  }
}

function write(record) {
  try {
    window.localStorage.setItem(KEY, JSON.stringify(record))
  } catch {
    /* the marker is a courtesy; failing to store it must not fail the connection */
  }
  try {
    window.dispatchEvent(new CustomEvent(EVENT))
  } catch {
    /* no window, no listeners */
  }
}

/** Record that this connection failed, with the message that explains it. */
export function markConnectFailed(id, message) {
  if (!id) return
  const record = read()
  record[id] = { at: Date.now(), message: String(message || '') }
  write(record)
}

/** Forget the failure: the connection opened, or the person closed it. */
export function clearConnectFailed(id) {
  if (!id) return
  const record = read()
  if (!(id in record)) return
  delete record[id]
  write(record)
}

/** `{ connectionId: { at, message } }` for every connection that failed last time. */
export function connectFailures() {
  return read()
}

/** Subscribe to changes. Returns an unsubscribe function. */
export function onConnectFailures(listener) {
  const handler = () => listener(read())
  window.addEventListener(EVENT, handler)
  return () => window.removeEventListener(EVENT, handler)
}
