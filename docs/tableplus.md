# Migrating from TablePlus

[← Back to the README](../README.md)

DB Desk can read the connection list that TablePlus already keeps on your Mac. You pick the ones you want,
and DB Desk copies the host, port, database, user, group, SSH details and — if you allow it — the saved
password.

The import button only appears in the **standalone macOS app**. The Hermes plugin runs inside another
product and cannot see TablePlus's app data.

## Before you start

- **TablePlus installed on the same Mac.** Open it once so it has written
  `~/Library/Application Support/com.tinyapp.TablePlus/Data/Connections.plist`.
- **DB Desk 0.17.4 or newer.**

## Import your connections

1. In DB Desk, click **+** (or **New connection**) to open the connection drawer.
2. Under the title, click **Import from TablePlus…**
3. DB Desk lists every TablePlus connection it can translate:
   - the **name**, **driver**, **host:port/database** and **TablePlus group**;
   - a **production** badge when TablePlus marks the connection as production;
   - a short note when something needs attention.
4. Untick anything you do not want. **Select none / Select all** and the filter box help with long lists.
5. Leave **Also import saved passwords** ticked if you want the passwords copied.
   macOS will show a permission sheet **once per saved password**. Enter your login password and choose
   **Always Allow** if you do not want to be asked again for that item.
6. Click **Import selected**.
7. Review the result: how many were imported, how many passwords were copied, and why anything was skipped.
   Click **Done**, then open each new connection and press **Test** once.

Importing is **idempotent by name**: a connection whose name already exists in DB Desk is skipped, not
duplicated. If you import again after adding a connection manually, the manual one wins.

## What is copied

| TablePlus | DB Desk |
|---|---|
| Connection name | Name |
| Driver (PostgreSQL, MySQL, MariaDB, MongoDB, Redis, …) | Type |
| Database host + port | Host + port |
| Database name | Database |
| Database user | User |
| Group | Group |
| Production environment | Production connection flag |
| `isOverSSH` connections | SSH host, port and user |
| Saved database password | Password (opt-in) |
| Saved SSH password | SSH password (opt-in) |

Anything TablePlus stores that DB Desk does not speak is reported as **skipped** with the reason.

## Connections that need attention

- **Local tunnels.** TablePlus entries whose host is `127.0.0.1` and whose real server is a bastion are
  usually manual `ssh -L` tunnels. DB Desk copies them as direct `127.0.0.1:port` connections; the tunnel
  must already be running. Start it the same way you did for TablePlus.
- **SSH private keys.** DB Desk's built-in tunnel currently asks for a password. A TablePlus connection
  that uses a private key is imported with its SSH fields, but you may need to switch to a password tunnel
  or a **custom tunnel command** in the connection form.
- **ClickHouse native ports.** TablePlus talks to ClickHouse on its native port (usually `9001`); DB Desk
  talks to the HTTP interface (`8123`, or `8443` with TLS). Connections on a native port are listed but
  cannot be imported as-is. Point the tunnel at `8123` first, then import or edit the port.
- **Unsupported drivers.** If DB Desk does not have an engine for the driver, the row is dimmed and the
  note names the driver. It is never imported as a wrong type.

## If the import button is missing

- You are in **Edit connection** — the importer is only on **New connection**.
- You are running the Hermes plugin rather than the standalone app.
- Your DB Desk is older than 0.17.4. Update from the picker or GitHub Releases.

## If TablePlus is not found

The dialog shows the path it looked for:

```
~/Library/Application Support/com.tinyapp.TablePlus/Data/Connections.plist
```

Check that TablePlus is installed for **this macOS user** and has been opened at least once. If you keep
TablePlus data somewhere else, import manually for now.

## Manual fallback

On Linux, Windows, or an older DB Desk, add each connection by hand:

1. In TablePlus, right-click the connection → **Edit Connection**, and note the host, port, database and
   user. Reveal the password with the eye icon, or open **Keychain Access** → search `TablePlus` → the item
   whose account ends in `_database` → **Show password**.
2. In DB Desk, create the connection with the same fields and group.
3. Copy the SSH tab details if the connection uses a bastion.
4. Save, then **Test**.
