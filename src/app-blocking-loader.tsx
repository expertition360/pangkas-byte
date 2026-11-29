import {
  createContext,
  useContext,
  useEffect,
  useRef,
  useSyncExternalStore,
  type ReactNode,
} from 'react'
import { LoadingSpinner } from './scanner/scanner-shared'

export interface AppActivityAction {
  label: string
  onClick: () => void
  disabled?: boolean
}

export interface AppActivity {
  key: string
  label: string
  detail?: string
  error?: string | null
  action?: AppActivityAction
  stats?: ReadonlyArray<{ label: string; value: string }>
  currentPath?: string
}

export interface AppActivityRegistry {
  getSnapshot: () => ReadonlyArray<AppActivity>
  subscribe: (listener: () => void) => () => void
  set: (activity: AppActivity) => void
  clear: (key: string) => void
}

export function isFocusableRestoreTarget(
  element: HTMLElement | null,
): element is HTMLElement {
  if (element === null || !element.isConnected) return false
  if (element.matches(':disabled')) return false
  if (element.closest('[hidden], [inert], [aria-hidden="true"]') !== null) {
    return false
  }
  const style = window.getComputedStyle(element)
  return style.display !== 'none' && style.visibility !== 'hidden'
}

export function focusVisibleDestination(): void {
  const destination = [
    document.querySelector<HTMLElement>('main[tabindex="-1"]'),
    document.querySelector<HTMLElement>(
      '[data-testid="results-table-heading"]',
    ),
    document.querySelector<HTMLElement>('main h1'),
  ].find(isFocusableRestoreTarget)
  destination?.focus({ preventScroll: true })
}

function sameActivity(left: AppActivity, right: AppActivity): boolean {
  if (
    left.key !== right.key ||
    left.label !== right.label ||
    left.detail !== right.detail ||
    left.error !== right.error ||
    left.currentPath !== right.currentPath ||
    left.action?.label !== right.action?.label ||
    left.action?.disabled !== right.action?.disabled ||
    left.action?.onClick !== right.action?.onClick
  ) {
    return false
  }
  if (left.stats?.length !== right.stats?.length) return false
  return (left.stats ?? []).every(
    (stat, index) =>
      stat.label === right.stats?.[index]?.label &&
      stat.value === right.stats?.[index]?.value,
  )
}

export function createAppActivityRegistry(): AppActivityRegistry {
  let snapshot: ReadonlyArray<AppActivity> = []
  const listeners = new Set<() => void>()

  const notify = (): void => {
    for (const listener of listeners) listener()
  }

  return {
    getSnapshot: () => snapshot,
    subscribe: (listener) => {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
    set: (activity) => {
      const existingIndex = snapshot.findIndex(
        (current) => current.key === activity.key,
      )
      if (
        existingIndex >= 0 &&
        sameActivity(snapshot[existingIndex], activity)
      ) {
        return
      }
      const next = snapshot.slice()
      if (existingIndex >= 0) next[existingIndex] = activity
      else next.push(activity)
      snapshot = next
      notify()
    },
    clear: (key) => {
      const next = snapshot.filter((activity) => activity.key !== key)
      if (next.length === snapshot.length) return
      snapshot = next
      notify()
    },
  }
}

const ActivityRegistryContext = createContext<AppActivityRegistry | null>(null)

export function AppBlockingProvider({
  children,
}: Readonly<{ children: ReactNode }>) {
  const registryRef = useRef<AppActivityRegistry | null>(null)
  registryRef.current ??= createAppActivityRegistry()
  const registry = registryRef.current
  const activities = useSyncExternalStore(
    registry.subscribe,
    registry.getSnapshot,
    registry.getSnapshot,
  )
  const blocked = activities.length > 0

  useEffect(() => {
    if (!blocked) return
    const body = document.body
    const previousOverflow = body.style.overflow
    const previousPaddingRight = body.style.paddingRight
    const previousBlocked = body.dataset.appBlocked
    const scrollbarWidth =
      window.innerWidth - document.documentElement.clientWidth
    body.dataset.appBlocked = 'true'
    body.style.overflow = 'hidden'
    if (scrollbarWidth > 0) body.style.paddingRight = `${scrollbarWidth}px`

    return () => {
      body.style.overflow = previousOverflow
      body.style.paddingRight = previousPaddingRight
      if (previousBlocked === undefined) delete body.dataset.appBlocked
      else body.dataset.appBlocked = previousBlocked
    }
  }, [blocked])

  return (
    <ActivityRegistryContext.Provider value={registry}>
      <div
        className="app-shell-content"
        aria-hidden={blocked ? true : undefined}
        inert={blocked}
      >
        {children}
      </div>
      <AppBlockingDialog activities={activities} />
    </ActivityRegistryContext.Provider>
  )
}

export function useAppBlockingActivity(activity: AppActivity | null): void {
  const registry = useContext(ActivityRegistryContext)
  const key = activity?.key ?? null

  useEffect(() => {
    if (registry === null || activity === null) return
    registry.set(activity)
  }, [activity, registry])

  useEffect(() => {
    if (registry === null || key === null) return
    return () => registry.clear(key)
  }, [key, registry])
}

function AppBlockingDialog({
  activities,
}: Readonly<{ activities: ReadonlyArray<AppActivity> }>) {
  const dialogRef = useRef<HTMLDivElement>(null)
  const actionRef = useRef<HTMLButtonElement>(null)
  const wasBlockedRef = useRef(false)
  const restoreFocusRef = useRef<HTMLElement | null>(null)
  const primary =
    activities.find((activity) => activity.key === 'scan') ?? activities[0]
  const blocked = primary !== undefined

  useEffect(() => {
    if (blocked && !wasBlockedRef.current) {
      const active = document.activeElement
      if (active instanceof HTMLElement && active !== document.body) {
        restoreFocusRef.current = active
      }
    }
    if (
      blocked &&
      (!wasBlockedRef.current ||
        !dialogRef.current?.contains(document.activeElement) ||
        document.activeElement?.matches(':disabled'))
    ) {
      if (primary?.action !== undefined && !primary.action.disabled) {
        actionRef.current?.focus()
      } else {
        dialogRef.current?.focus()
      }
    }

    if (!blocked && wasBlockedRef.current) {
      const receiptDialog = document.querySelector(
        '[data-testid="receipt-drawer"]',
      )
      if (receiptDialog === null) {
        if (isFocusableRestoreTarget(restoreFocusRef.current)) {
          restoreFocusRef.current.focus()
        } else {
          focusVisibleDestination()
        }
      }
      restoreFocusRef.current = null
    }
    wasBlockedRef.current = blocked
  }, [blocked, primary?.action, primary?.key])

  useEffect(() => {
    if (!blocked) return
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault()
        event.stopPropagation()
        return
      }
      if (event.key !== 'Tab' || dialogRef.current === null) return
      const controls = [
        ...dialogRef.current.querySelectorAll<HTMLElement>(
          'button:not([disabled]), [tabindex]:not([tabindex="-1"])',
        ),
      ]
      const first = controls[0] ?? dialogRef.current
      const last = controls.at(-1) ?? dialogRef.current
      if (!dialogRef.current.contains(document.activeElement)) {
        event.preventDefault()
        first.focus()
      } else if (event.shiftKey && document.activeElement === first) {
        event.preventDefault()
        last.focus()
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault()
        first.focus()
      }
    }
    const onFocusIn = (event: FocusEvent): void => {
      if (
        dialogRef.current !== null &&
        event.target instanceof Node &&
        !dialogRef.current.contains(event.target)
      ) {
        event.preventDefault()
        dialogRef.current.focus()
      }
    }
    document.addEventListener('keydown', onKeyDown, true)
    document.addEventListener('focusin', onFocusIn, true)
    return () => {
      document.removeEventListener('keydown', onKeyDown, true)
      document.removeEventListener('focusin', onFocusIn, true)
    }
  }, [blocked])

  if (!blocked || primary === undefined) return null

  return (
    <div
      className="pb-app-blocking-backdrop"
      data-testid="app-blocking-loader"
      onPointerDown={(event) => event.preventDefault()}
    >
      <div
        ref={dialogRef}
        className="pb-app-blocking-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="app-blocking-title"
        aria-describedby="app-blocking-detail"
        aria-busy="true"
        tabIndex={-1}
        onPointerDown={(event) => event.stopPropagation()}
      >
        <progress
          className="pb-app-blocking-progress"
          aria-label={primary.label}
        />
        <div className="pb-app-blocking-heading">
          <LoadingSpinner size="md" />
          <div>
            <h2 id="app-blocking-title">{primary.label}</h2>
            <p id="app-blocking-detail">
              {primary.detail ?? 'Pangkas Byte is working. Please wait.'}
            </p>
          </div>
        </div>

        {primary.stats !== undefined && primary.stats.length > 0 && (
          <dl className="pb-app-blocking-stats">
            {primary.stats.map((stat) => (
              <div key={stat.label}>
                <dt>{stat.label}</dt>
                <dd>{stat.value}</dd>
              </div>
            ))}
          </dl>
        )}

        {primary.currentPath !== undefined &&
          primary.currentPath.length > 0 && (
            <code className="pb-app-blocking-path" title={primary.currentPath}>
              {primary.currentPath}
            </code>
          )}

        {primary.error !== undefined && primary.error !== null && (
          <p className="pb-app-blocking-error" role="alert">
            {primary.error}
          </p>
        )}

        {activities.length > 1 && (
          <ul
            className="pb-app-blocking-activities"
            aria-label="Work in progress"
          >
            {activities.map((activity) => (
              <li key={activity.key}>
                <span>{activity.label}</span>
                {activity.key !== primary.key &&
                  activity.detail !== undefined && (
                    <span>{activity.detail}</span>
                  )}
              </li>
            ))}
          </ul>
        )}

        {primary.action !== undefined && (
          <button
            ref={actionRef}
            type="button"
            className="pb-btn pb-btn--ghost pb-app-blocking-action"
            disabled={primary.action.disabled}
            onClick={primary.action.onClick}
          >
            {primary.action.label}
          </button>
        )}
      </div>
    </div>
  )
}
