/**
 * The horse.
 *
 * DB Desk's mark is a horse — it is on the title of the site and in the app icon — so the one easter egg is the
 * one the brand already promised: type the Konami code anywhere the app is not asking for input, and a horse
 * gallops across the bottom of the window and leaves.
 *
 * Rules it keeps so it stays a gift and not a nuisance:
 *
 * - **It never eats a keystroke.** Nothing here calls `preventDefault`, so every shortcut the app already has
 *   still fires while someone is halfway through the sequence.
 * - **It never fires inside a field.** A query editor is where people type "a" and "b" on purpose.
 * - **It cleans up after itself.** The element is removed on animation end *and* on a timer, because a window
 *   that is hidden when the animation finishes never fires the event.
 * - **It respects `prefers-reduced-motion`.** Reduced motion means a horse that is simply *there* for a moment,
 *   not one that gallops; motion is the treat, not the message.
 * - **It writes nothing.** No state, no prefs, no storage keys — closing the window forgets it completely.
 */

const SEQUENCE = [
  'ArrowUp',
  'ArrowUp',
  'ArrowDown',
  'ArrowDown',
  'ArrowLeft',
  'ArrowRight',
  'ArrowLeft',
  'ArrowRight',
  'b',
  'a',
]

const CLASS = 'dbd-horse'
const GALLOP_MS = 2600
const STILL_MS = 900

/** True when the keystroke belongs to something the person is typing into. */
export function inEditableField(target) {
  if (!target || typeof target !== 'object') return false
  const tag = String(target.tagName || '').toLowerCase()
  if (tag === 'input' || tag === 'textarea' || tag === 'select') return true
  if (target.isContentEditable) return true
  // CodeMirror/Monaco and friends put a contenteditable deep inside a container with a role.
  const role = String(target.getAttribute?.('role') || '')
  return role === 'textbox' || role === 'searchbox'
}

/** Whether the system asked for the quiet version. */
export function prefersReducedMotion() {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return false
  try {
    return window.matchMedia('(prefers-reduced-motion: reduce)').matches
  } catch {
    return false
  }
}

/** Put a horse on the screen and take it away again. Exported so a test can call it without typing. */
export function gallop(doc = typeof document === 'undefined' ? null : document, reduced = prefersReducedMotion()) {
  if (!doc || !doc.body) return null
  // One at a time: a second trigger replaces the first rather than stacking them.
  doc.querySelectorAll(`.${CLASS}`).forEach((node) => node.remove())

  const horse = doc.createElement('div')
  horse.className = reduced ? `${CLASS} ${CLASS}--still` : CLASS
  horse.setAttribute('aria-hidden', 'true')
  horse.textContent = '🐴'
  doc.body.appendChild(horse)

  const remove = () => horse.remove()
  const ms = reduced ? STILL_MS : GALLOP_MS
  horse.addEventListener('animationend', remove, { once: true })
  // The animation event does not fire while the window is hidden, so the timer is the guarantee.
  setTimeout(remove, ms + 400)
  return horse
}

/**
 * Listen for the sequence. Returns an uninstall function so a React effect can clean up after itself.
 */
export function installEasterEgg(win = typeof window === 'undefined' ? null : window) {
  if (!win || typeof win.addEventListener !== 'function') return () => {}
  let index = 0

  const onKeyDown = (event) => {
    if (inEditableField(event.target)) {
      index = 0
      return
    }
    const key = event.key && event.key.length === 1 ? event.key.toLowerCase() : event.key
    if (key === SEQUENCE[index]) {
      index += 1
      if (index === SEQUENCE.length) {
        index = 0
        gallop(win.document)
      }
      return
    }
    // A wrong key starts the sequence over — and if that key happens to be the first one, it counts.
    index = key === SEQUENCE[0] ? 1 : 0
  }

  win.addEventListener('keydown', onKeyDown)
  return () => win.removeEventListener('keydown', onKeyDown)
}
