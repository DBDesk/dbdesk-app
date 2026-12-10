/**
 * Where a connection *is*, as one line of text.
 *
 * Not every engine is a server. A file engine has no host and no port, and a URL engine's "host" is a scheme —
 * so printing `host:port/dbname` for all of them produced `:///tmp/analytics.duckdb` and
 * `http://127.0.0.1:58888:/`. The shape is a property of the engine, so it is decided here, once.
 *
 * Kinds are grouped by how the connection is reached, not by vendor:
 *
 *   file  — one path on this machine
 *   url   — an endpoint, where the address already carries its scheme
 *   server— host + port + database
 */

/** Engines that are a file on disk: the path is the whole address. */
export const FILE_KINDS = ['sqlite', 'duckdb']

/** Engines reached at a URL: the address is the URL, and a database name is not part of it. */
export const URL_KINDS = ['mcp', 'http', 'libsql']

function present(value) {
  return typeof value === 'string' ? value.trim() : ''
}

/** `host:port`, or whichever half exists. Never a bare colon. */
export function addressOf(connection) {
  const host = present(connection?.host)
  const port = Number(connection?.port) || 0
  if (host && port > 0) return `${host}:${port}`
  return host
}

/**
 * The one-line target shown under a connection's name.
 *
 * `sqlite`/`duckdb` → the path · `mcp` → the server it talks to · `http`/`libsql` → the URL · everything else
 * → `host:port/database`, with each part dropped when it is empty rather than printed as punctuation.
 */
export function connectionTarget(connection) {
  if (!connection) return ''
  const kind = present(connection.kind) || 'postgres'

  if (FILE_KINDS.includes(kind)) return present(connection.dbname)

  if (kind === 'mcp') {
    const server = present(connection.mcp_server) || present(connection.mcp_url)
    // Just the server. The caller already prints the kind ("MCP") in front of it, and prefixing it here too
    // produced "MCP · MCP · https://…" on every MCP card.
    return server || 'MCP'
  }

  if (URL_KINDS.includes(kind)) {
    // an http gateway stores its URL as-is; libSQL stores the scheme+host in `host` and the port beside it
    const url = present(connection.http_url) || present(connection.host)
    if (!url) return present(connection.dbname)
    const withPort = Number(connection.port) > 0 && !/:\d+(\/|$)/.test(url) ? `${url}:${connection.port}` : url
    return present(connection.dbname) && !withPort ? present(connection.dbname) : withPort
  }

  const address = addressOf(connection)
  const database = present(connection.dbname)
  if (address && database) return `${address}/${database}`
  return address || database
}

/**
 * The same connection as the header line shows it: `user@host:port/database` for a server, the plain target
 * everywhere else — a file has no user to talk to.
 */
export function connectionEndpoint(connection) {
  if (!connection) return ''
  const kind = present(connection.kind) || 'postgres'
  if (FILE_KINDS.includes(kind) || URL_KINDS.includes(kind)) return connectionTarget(connection)
  const user = present(connection.user)
  const target = connectionTarget(connection)
  return user ? `${user}@${target}` : target
}
